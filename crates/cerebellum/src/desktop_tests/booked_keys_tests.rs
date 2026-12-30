use cerebellum_computer::platform::BookedRelease::{Ended, PersonActive};
use cerebellum_desktop::for_tests::ScriptedBookedKeys;
use std::sync::Arc;
use std::time::Duration;

#[tokio::test(start_paused = true)]
async fn a_module_that_ends_releases_booked_keys_within_its_teardown() {
    let end = |script: &ScriptedBookedKeys| {
        let planes = crate::Planes::with_browser_config_journaling(
            Arc::new(crate::HealthState::default()),
            None,
            crate::JournalPersistence::Isolated,
        );
        let mut teardown = crate::ShutdownTeardown::new(&planes, None, None, None);
        Arc::get_mut(&mut teardown.0)
            .expect("a new teardown has one owner")
            .booked_keys = Some(script.booked_keys());
        teardown
    };

    let idle = ScriptedBookedKeys::new([PersonActive(Duration::from_millis(400)), Ended]);
    idle.book();
    end(&idle).run_or_join().await;
    assert_eq!(idle.asked().len(), 2);
    assert!(idle.is_clear());

    // A person who keeps typing doesn't hold the module up.
    let busy = ScriptedBookedKeys::new(std::iter::repeat_n(
        PersonActive(Duration::from_millis(1_000)),
        6,
    ));
    busy.book();
    end(&busy).run_or_join().await;
    assert!(!busy.is_clear());
    let last = *busy.asked().last().unwrap();
    assert!(last <= crate::browser_session::SHUTDOWN_IN_FLIGHT_WAIT_MAX.as_millis());
}
