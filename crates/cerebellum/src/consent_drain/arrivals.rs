//! What tells the module's reader to look, apart from the calls: Approvals says
//! that a card was settled ([`card_settled`]), or the daemon's catalog changed, as
//! it does when Approvals comes back or was updated.
//!
//! Both come by themselves, so nobody asks at intervals. Only a lost connection is
//! opened again after a pause.

use std::future::Future;
use std::time::Duration;

pub(crate) mod card_settled;

const FIRST_PAUSE: Duration = Duration::from_secs(1);
const LAST_PAUSE: Duration = Duration::from_secs(30);

/// Stops its work when it is dropped.
pub(crate) struct Task(tokio::task::JoinHandle<()>);

impl Task {
    pub(crate) fn spawn(work: impl Future<Output = ()> + Send + 'static) -> Self {
        Self(tokio::spawn(work))
    }
}

impl Drop for Task {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Why a source of changes ended.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Ended {
    Lost,
    /// This daemon, or this version of a library, doesn't offer it. Asking again
    /// gives the same answer.
    NotOffered,
}

/// Something that says that it changed. The first change is the present state, so
/// that nothing which happened before the connection stood is missed.
pub(crate) trait Changes: Send {
    fn next(&mut self) -> impl Future<Output = Result<(), Ended>> + Send;
}

/// Call `look` for each change. A lost source is opened again, first soon and then
/// less often.
pub(crate) async fn follow<C: Changes, F>(open: impl Fn() -> F, look: impl Fn())
where
    F: Future<Output = Result<C, Ended>>,
{
    let mut pause = FIRST_PAUSE;
    loop {
        let ended = match open().await {
            Ok(mut changes) => loop {
                match changes.next().await {
                    Ok(()) => {
                        pause = FIRST_PAUSE;
                        look();
                    }
                    Err(ended) => break ended,
                }
            },
            Err(ended) => ended,
        };
        if ended == Ended::NotOffered {
            return;
        }
        tokio::time::sleep(pause).await;
        pause = (pause * 2).min(LAST_PAUSE);
    }
}

#[cfg(not(test))]
mod catalog {
    use super::{Changes, Ended};
    use subc_client_rs::consumer::{CallError, CatalogSubscription, ConsumerOptions};
    use subc_client_rs::SubcConsumer;

    pub(crate) struct Catalog {
        generations: CatalogSubscription,
        _connection: SubcConsumer,
    }

    fn ended(error: &CallError) -> Ended {
        match error {
            CallError::Module(_) => Ended::NotOffered,
            _ => Ended::Lost,
        }
    }

    impl Catalog {
        pub(crate) async fn open(connection_file: &std::path::Path) -> Result<Self, Ended> {
            let connection = SubcConsumer::connect(connection_file, ConsumerOptions::default())
                .await
                .map_err(|_| Ended::Lost)?;
            let generations = connection
                .catalog_watch()
                .await
                .map_err(|error| ended(&error))?;
            Ok(Self {
                generations,
                _connection: connection,
            })
        }
    }

    impl Changes for Catalog {
        async fn next(&mut self) -> Result<(), Ended> {
            match self.generations.next().await {
                Ok(Some(_)) => Ok(()),
                Ok(None) => Err(Ended::Lost),
                Err(error) => Err(ended(&error)),
            }
        }
    }
}

/// Look whenever another version of Approvals can be there.
#[cfg(not(test))]
pub(crate) async fn catalog_changes(connection_file: std::path::PathBuf, planes: crate::Planes) {
    follow(
        || catalog::Catalog::open(&connection_file),
        || planes.consent_drain.look(),
    )
    .await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Mutex,
    };

    struct Script(VecDeque<Result<(), Ended>>);

    impl Changes for Script {
        async fn next(&mut self) -> Result<(), Ended> {
            match self.0.pop_front() {
                Some(change) => change,
                None => std::future::pending().await,
            }
        }
    }

    async fn followed(openings: Vec<Result<Vec<Result<(), Ended>>, Ended>>) -> (usize, usize) {
        let (opened, looked) = (AtomicUsize::new(0), AtomicUsize::new(0));
        let openings = Mutex::new(VecDeque::from(openings));
        let following = follow(
            || {
                let next = openings.lock().unwrap().pop_front();
                async {
                    opened.fetch_add(1, Ordering::SeqCst);
                    match next {
                        Some(next) => next.map(|changes| Script(changes.into())),
                        None => std::future::pending().await,
                    }
                }
            },
            || {
                looked.fetch_add(1, Ordering::SeqCst);
            },
        );
        let _ = tokio::time::timeout(Duration::from_secs(24 * 60 * 60), following).await;
        (opened.into_inner(), looked.into_inner())
    }

    #[tokio::test(start_paused = true)]
    async fn each_change_makes_one_look_and_a_lost_source_is_opened_again() {
        assert_eq!(
            followed(vec![
                Ok(vec![Ok(()), Ok(()), Err(Ended::Lost)]),
                Err(Ended::Lost),
                Ok(vec![Ok(())]),
            ])
            .await,
            (3, 3)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_day_in_which_nothing_changes_makes_no_look() {
        assert_eq!(followed(vec![Ok(vec![Ok(())])]).await, (1, 1));
    }

    #[tokio::test(start_paused = true)]
    async fn a_source_that_isnt_offered_isnt_opened_again() {
        assert_eq!(followed(vec![Err(Ended::NotOffered)]).await, (1, 0));
    }
}
