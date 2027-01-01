//! Read-only measurements for the attended, single-account Mail fixture.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Refusal {
    Permission,
    Account,
}

pub struct Preflight(());

#[cfg(all(
    feature = "desk-probe",
    target_os = "macos",
    mail_source_reviewed,
    not(test)
))]
mod host;
#[cfg(all(
    feature = "desk-probe",
    target_os = "macos",
    mail_source_reviewed,
    not(test)
))]
pub(crate) use host::{attended_worker, PositionFile};

/// Do not ask the account question unless passive permission was confirmed.
pub fn preflight(
    permission: impl FnOnce() -> Option<i32>,
    only_made_up_account: impl FnOnce() -> bool,
) -> Result<Preflight, Refusal> {
    if permission() != Some(0) {
        return Err(Refusal::Permission);
    }
    if !only_made_up_account() {
        return Err(Refusal::Account);
    }
    Ok(Preflight(()))
}

#[cfg(all(feature = "desk-probe", target_os = "macos"))]
pub use measurement::{measure, Measurement};

#[cfg(all(feature = "desk-probe", target_os = "macos"))]
mod measurement {
    use std::{
        sync::Arc,
        time::{Duration, Instant},
    };

    use cerebellum_macos::apple_mail::MailProcess;

    use super::Preflight;
    use crate::mail_address::{
        apple::{AppleMail, Native},
        assigned::{
            accounts::Loopback,
            attended::decide,
            open::{Body, Open, OpenResult},
            scan::{Revision, Scan, ScanPage},
        },
        page::{Direction, PageQuery},
        MailWorker,
    };

    pub struct Measurement {
        pub inbox_count: usize,
        pub page_count: usize,
        pub page_time: Duration,
        pub open_time: Option<Duration>,
        pub text_count: usize,
    }

    /// Measure one page and, if it admits a message, one checked open. The
    /// worker checks the fixture again before it asks about an Inbox.
    pub fn measure(
        process: MailProcess,
        _preflight: Preflight,
        limit: Duration,
    ) -> Result<Measurement, &'static str> {
        let source = AppleMail::new(Arc::new(Native::attended()), Arc::default())
            .for_attended_process(process);
        let worker = MailWorker::start(source).map_err(|_| "could not start the Mail worker")?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .map_err(|_| "could not start the Mail runtime")?;

        runtime.block_on(async {
            let fixture = Loopback::AttendedFixture;
            let inventory = worker
                .assigned_picker(fixture, Instant::now() + limit)
                .await
                .ok()
                .and_then(Result::ok)
                .ok_or("could not confirm the single synthetic Mail account")?;
            let [row] = inventory.rows() else {
                return Err("could not confirm the single synthetic Mail account");
            };
            let binding = row
                .select()
                .map_err(|_| "the synthetic Mail account is not eligible")?;
            let revision = Revision("attended-example-com-v1".into());
            let scan = Scan {
                binding: binding.clone(),
                revision: revision.clone(),
                query: PageQuery {
                    direction: Direction::NewestFirst,
                    oldest_second: None,
                    newest_second: None,
                    after: None,
                },
                continuation: None,
                decide: Box::new(decide),
            };

            let started = Instant::now();
            let page = worker.assigned_page(scan, fixture, started + limit).await;
            let page_time = started.elapsed();
            let released = match page {
                Ok(Ok(ScanPage::Complete(page) | ScanPage::More(page, _))) => page,
                _ => return Err("the assigned Mail page did not complete"),
            };
            let mut measurement = Measurement {
                inbox_count: released.inbox_count,
                page_count: released.rows.len(),
                page_time,
                open_time: None,
                text_count: 0,
            };
            if let Some(row) = released.rows.into_iter().next() {
                let open = Open {
                    binding,
                    revision,
                    reference: row.reference,
                    decide: Box::new(decide),
                };
                let started = Instant::now();
                let result = worker.assigned_open(open, fixture, started + limit).await;
                let open_time = started.elapsed();
                let Ok(OpenResult::Opened(opened)) = result else {
                    return Err("the assigned Mail open did not complete");
                };
                measurement.open_time = Some(open_time);
                measurement.text_count = usize::from(matches!(opened.body, Body::Text(_)));
            }
            Ok(measurement)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passive_permission_precedes_the_legacy_account_question() {
        for answer in [None, Some(-1744), Some(-1743), Some(-600), Some(1)] {
            assert_eq!(
                preflight(
                    || answer,
                    || panic!("asked about accounts without permission")
                )
                .err(),
                Some(Refusal::Permission),
            );
        }
        assert_eq!(
            preflight(|| Some(0), || false).err(),
            Some(Refusal::Account)
        );
        assert!(preflight(|| Some(0), || true).is_ok());
    }
}
