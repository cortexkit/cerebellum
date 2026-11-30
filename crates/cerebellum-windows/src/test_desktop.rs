use std::sync::Mutex;

static DESKTOP: Mutex<()> = Mutex::new(());

/// Serialize tests that show windows or use the foreground desktop in this
/// binary. Create and destroy the fixture window inside `exercise`.
pub(crate) fn with_window_fixture(exercise: impl FnOnce()) {
    // The lock protects no data; poisoning must not turn one failure into many.
    let _desktop = DESKTOP
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    exercise();
}

#[test]
fn window_fixture_scope_excludes_a_contending_test() {
    with_window_fixture(|| {
        let blocked = std::thread::spawn(|| {
            matches!(DESKTOP.try_lock(), Err(std::sync::TryLockError::WouldBlock))
        })
        .join()
        .unwrap();
        assert!(blocked, "another test could take the desktop fixture lock");
    });
}
