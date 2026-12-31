#[cfg(test)]
mod tests {
    use std::time::Duration;

    use cerebellum_permissions::bus_health::{ConnectionHealth, BUS_UNREACHABLE_AFTER};
    use cortexkit_bus_client::ConnectionState;
    use tokio::{sync::watch, time::Instant};

    /// A computer that wakes up needs some seconds to connect again. Nobody may read that
    /// it can't, as if it had tried all night.
    #[tokio::test(start_paused = true)]
    async fn the_hours_of_a_sleep_are_no_outage() {
        const NIGHT: Duration = Duration::from_secs(8 * 60 * 60);
        for (seen_before, monotonic_goes_on) in
            [(false, false), (false, true), (true, false), (true, true)]
        {
            let case = format!("seen before {seen_before}, goes on {monotonic_goes_on}");
            let (sender, receiver) = watch::channel(ConnectionState::Connected);
            let health = ConnectionHealth::new(receiver);
            let unreachable = |unix_now_ms, slept| {
                health.unreachable_after_for_test(Instant::now(), unix_now_ms, slept)
            };
            let awake = health.slept_for_test();
            assert!(!unreachable(1_000, awake));
            sender.send_replace(ConnectionState::Reconnecting {
                since_unix_ms: 1_000,
            });
            if seen_before {
                assert!(!unreachable(2_000, awake));
            }

            // Windows counts the sleep on its monotonic clock, the others don't.
            if monotonic_goes_on {
                tokio::time::advance(NIGHT).await;
            }
            let woken_ms = 2_000 + NIGHT.as_millis() as u64;
            let slept = awake + NIGHT;
            assert!(!unreachable(woken_ms, slept), "{case}");
            tokio::time::advance(BUS_UNREACHABLE_AFTER).await;
            assert!(
                unreachable(woken_ms + 60_000, slept),
                "{case}: it still counts after a minute"
            );
        }
    }
}
