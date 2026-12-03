use std::{
    cell::{Cell, RefCell},
    time::{Duration, Instant},
};

use cerebellum_linux::x11::Error;

const MAX_ATTEMPTS: usize = 5;
const RETRY_DELAY: Duration = Duration::from_millis(200);

pub(super) struct Reconnect<'a, C> {
    connection: RefCell<Option<C>>,
    stalls: &'a Cell<usize>,
}

impl<'a, C> Reconnect<'a, C> {
    pub(super) fn new(stalls: &'a Cell<usize>) -> Self {
        Self {
            connection: RefCell::new(None),
            stalls,
        }
    }

    pub(super) async fn observe<T>(
        &self,
        deadline: Instant,
        mut open: impl FnMut() -> Result<C, Error>,
        mut read: impl FnMut(&C) -> Result<T, Error>,
    ) -> Result<T, Error> {
        for attempt in 1..=MAX_ATTEMPTS {
            if Instant::now() >= deadline {
                break;
            }
            let result = {
                let mut connection = self.connection.borrow_mut();
                if connection.is_none() {
                    match open() {
                        Ok(opened) => *connection = Some(opened),
                        Err(Error::Connection) => (),
                        Err(other) => return Err(other),
                    }
                }
                if connection.is_some() && Instant::now() >= deadline {
                    break;
                }
                connection
                    .as_ref()
                    .ok_or(Error::Connection)
                    .and_then(&mut read)
            };
            match result {
                Err(Error::Connection) => {
                    // A timed-out stream can still have a late reply queued.
                    // Do not sample it again, even if this observer is cancelled.
                    self.connection.take();
                    self.stalls.set(self.stalls.get() + 1);
                }
                Ok(_) if Instant::now() >= deadline => break,
                other => return other,
            }
            if attempt == MAX_ATTEMPTS
                || deadline.saturating_duration_since(Instant::now()) <= RETRY_DELAY
            {
                break;
            }
            tokio::time::sleep(RETRY_DELAY).await;
        }
        Err(Error::Connection)
    }

    pub(super) fn send_once<T>(
        &self,
        send: impl FnOnce(&C) -> Result<T, Error>,
    ) -> Result<T, Error> {
        send(self.connection.borrow().as_ref().ok_or(Error::Connection)?)
    }

    pub(super) fn key_events(&self, count: usize) -> KeyEvents {
        KeyEvents {
            stalls: self.stalls.get(),
            count,
        }
    }
}

pub(super) struct KeyEvents {
    stalls: usize,
    count: usize,
}

impl KeyEvents {
    pub(super) fn count_since(&self, before: &Self) -> Option<usize> {
        // A fresh XI2 subscription cannot account for events on the old one.
        (self.stalls == before.stalls).then_some(self.count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_transport_failure_reopens_before_repeating_the_read() {
        let stalls = Cell::new(0);
        let observation = Reconnect::new(&stalls);
        let mut opened = 0;
        let mut reads = Vec::new();
        let start = Instant::now();
        let result = observation
            .observe(
                start + Duration::from_secs(8),
                || {
                    opened += 1;
                    Ok(opened)
                },
                |&connection| {
                    reads.push(connection);
                    if connection == 1 {
                        Err(Error::Connection)
                    } else {
                        Ok(connection)
                    }
                },
            )
            .await;
        assert_eq!(
            result,
            Ok(2),
            "a read must survive losing its first connection"
        );
        assert_eq!(opened, 2);
        assert_eq!(reads, [1, 2]);
        assert_eq!(stalls.get(), 1);
        assert!(start.elapsed() >= Duration::from_millis(200));
    }

    #[tokio::test]
    async fn a_wrong_or_missing_window_is_not_retried() {
        let stalls = Cell::new(0);
        let observation = Reconnect::new(&stalls);
        let mut reads = 0;
        let deadline = Instant::now() + Duration::from_secs(8);
        // The ownership guard uses None for a wrong target and the X11 error
        // for a window that no longer exists.
        let mismatch = observation
            .observe(
                deadline,
                || Ok(()),
                |_| {
                    reads += 1;
                    Ok(None::<u32>)
                },
            )
            .await;
        let missing = observation
            .observe(
                deadline,
                || Ok(()),
                |_| {
                    reads += 1;
                    Err::<(), _>(Error::WindowGone)
                },
            )
            .await;
        assert_eq!(mismatch, Ok(None));
        assert_eq!(missing, Err(Error::WindowGone));
        assert_eq!(reads, 2);
        assert_eq!(stalls.get(), 0);
    }

    #[tokio::test]
    async fn transport_attempts_stop_at_five_or_when_the_pause_cannot_fit() {
        let stalls = Cell::new(0);
        let observation = Reconnect::<()>::new(&stalls);
        let result = observation
            .observe(
                Instant::now() + Duration::from_secs(8),
                || Err(Error::Connection),
                |_| Ok(()),
            )
            .await;
        assert_eq!(result, Err(Error::Connection));
        assert_eq!(stalls.get(), 5);

        let deadline = Instant::now() + Duration::from_millis(190);
        let result = observation
            .observe(deadline, || Ok(()), |_| Err::<(), _>(Error::Connection))
            .await;
        assert_eq!(result, Err(Error::Connection));
        assert_eq!(stalls.get(), 6);
    }

    #[tokio::test]
    async fn zero_raw_events_after_reconnecting_is_not_a_valid_witness() {
        let stalls = Cell::new(0);
        let observation = Reconnect::new(&stalls);
        let baseline = observation.key_events(0);
        assert_eq!(observation.key_events(0).count_since(&baseline), Some(0));
        let mut opened = 0;
        observation
            .observe(
                Instant::now() + Duration::from_secs(8),
                || {
                    opened += 1;
                    Ok(opened)
                },
                |&connection| {
                    if connection == 1 {
                        Err(Error::Connection)
                    } else {
                        Ok(())
                    }
                },
            )
            .await
            .unwrap();
        assert_eq!(observation.key_events(0).count_since(&baseline), None);
    }
}
