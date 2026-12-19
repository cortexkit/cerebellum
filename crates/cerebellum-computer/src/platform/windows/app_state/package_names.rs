//! Read the person's registered package names within a time bound.

use crate::app_state::source::AppStateReadError;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// Run `read` on its own thread and wait at most `timeout` for it. The
/// package manager call cannot be cancelled, so a read that is still running
/// keeps later reads from starting rather than piling up behind it.
pub(super) fn package_names_within(
    timeout: Duration,
    read: impl FnOnce() -> std::io::Result<Vec<String>> + Send + 'static,
) -> Result<Vec<String>, AppStateReadError> {
    static RUNNING: AtomicBool = AtomicBool::new(false);
    struct Running;
    impl Drop for Running {
        fn drop(&mut self) {
            RUNNING.store(false, Ordering::Release);
        }
    }
    if timeout.is_zero() || RUNNING.swap(true, Ordering::Acquire) {
        return Err(AppStateReadError::Unreadable);
    }
    let running = Running;
    let (send, receive) = std::sync::mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("windows-package-names".into())
        .spawn(move || {
            let names = read();
            drop(running);
            let _ = send.send(names);
        })
        .map_err(|_| AppStateReadError::Unreadable)?;
    match receive.recv_timeout(timeout) {
        Ok(Ok(names)) => Ok(names),
        _ => Err(AppStateReadError::Unreadable),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_package_names_time_out_and_do_not_pile_up() {
        let (release, wait) = std::sync::mpsc::channel::<()>();
        assert!(package_names_within(Duration::from_millis(50), move || {
            let _ = wait.recv();
            Ok(vec!["Late".into()])
        })
        .is_err());
        // The first read is still running, so a second one does not start.
        assert!(package_names_within(Duration::from_secs(1), || {
            panic!("a second read started while the first was running")
        })
        .is_err());
        drop(release);
        let mut names = Err(AppStateReadError::Unreadable);
        for _ in 0..100 {
            names = package_names_within(Duration::from_secs(1), || Ok(vec!["Calculator".into()]));
            if names.is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(names.unwrap(), ["Calculator"]);
        assert!(package_names_within(Duration::ZERO, || Ok(Vec::new())).is_err());
    }
}
