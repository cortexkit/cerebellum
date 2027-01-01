use std::{
    io,
    path::Path,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};

use cerebellum_ability::Token;
use tokio::{
    io::{duplex, DuplexStream},
    time::{timeout, Instant},
};

use super::*;
use crate::{
    ability_helper::{
        permission_prompt::Reader, read_frame, write_frame, Channel, HelperFuture, Launcher,
        PermissionStatus, Process, Reply, Request, REPLY_MAX, REQUEST_MAX,
    },
    ability_source::UnitKind,
};

const LIMIT: Duration = Duration::from_secs(2);

#[derive(Default)]
struct Lifecycle {
    launches: AtomicUsize,
    kills: AtomicUsize,
    reaps: AtomicUsize,
}

struct LauncherFixture {
    stream: Mutex<Option<DuplexStream>>,
    life: Arc<Lifecycle>,
}

struct ProcessFixture {
    stream: Option<DuplexStream>,
    life: Arc<Lifecycle>,
}

impl Launcher for LauncherFixture {
    fn start<'a>(
        &'a self,
        kind: UnitKind,
        _: &'a Path,
    ) -> HelperFuture<'a, io::Result<Box<dyn Process>>> {
        Box::pin(async move {
            assert_eq!(kind, UnitKind::Pim);
            self.life.launches.fetch_add(1, Ordering::SeqCst);
            Ok(Box::new(ProcessFixture {
                stream: Some(
                    self.stream
                        .lock()
                        .unwrap()
                        .take()
                        .expect("only one reader was expected"),
                ),
                life: self.life.clone(),
            }) as Box<dyn Process>)
        })
    }
}

impl Process for ProcessFixture {
    fn channel(&mut self) -> &mut dyn Channel {
        self.stream.as_mut().unwrap()
    }
    fn has_exited(&mut self) -> io::Result<bool> {
        Ok(false)
    }
    fn kill(&mut self) -> io::Result<()> {
        self.life.kills.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
    fn close_channel(&mut self) {
        drop(self.stream.take());
    }
    fn reap(&mut self) -> HelperFuture<'_, io::Result<()>> {
        Box::pin(async {
            assert!(self.stream.is_none());
            self.life.reaps.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
    }
}

fn fixture() -> (Arc<LauncherFixture>, DuplexStream) {
    let (reader, host) = duplex(4096);
    (
        Arc::new(LauncherFixture {
            stream: Mutex::new(Some(host)),
            life: Arc::default(),
        }),
        reader,
    )
}

async fn setup(reader: &mut DuplexStream, reply: Reply) {
    write_frame(
        reader,
        &Reply::Hello {
            build_commit: "fixture".into(),
        },
        REPLY_MAX,
    )
    .await
    .unwrap();
    assert!(matches!(
        read_frame(reader, REQUEST_MAX).await.unwrap(),
        Request::Setup {
            token: Token::Calendar
        }
    ));
    write_frame(reader, &reply, REPLY_MAX).await.unwrap();
}

async fn ask(launcher: Arc<LauncherFixture>, tasks: &Tasks) -> Reading {
    tasks
        .request(Row::Calendars, move |stop, send| async move {
            let stopping = || stopped(&stop);
            Reader::fixture(launcher.as_ref())
                .ask(
                    Token::Calendar,
                    Instant::now() + LIMIT,
                    &stopping,
                    &stopping,
                    |start| {
                        send.send_replace(Some(prompt_reading(Row::Calendars, start)));
                    },
                )
                .await;
        })
        .await
}

#[tokio::test]
async fn permission_request_sends_proceed_only_after_prompting() {
    for (before, expected) in [
        (
            Reply::Setup {
                status: PermissionStatus::Granted,
            },
            State::Granted,
        ),
        (Reply::Status { tokens: vec![] }, State::Unknown),
    ] {
        let tasks = Tasks::default();
        let (launcher, mut reader) = fixture();
        let (answer, ()) = timeout(LIMIT, async {
            tokio::join!(ask(launcher.clone(), &tasks), async {
                setup(&mut reader, before).await;
                let extra: io::Result<Request> = read_frame(&mut reader, REQUEST_MAX).await;
                assert_eq!(extra.unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
            })
        })
        .await
        .unwrap();
        assert_eq!(answer.state, expected);
        assert_eq!(launcher.life.reaps.load(Ordering::SeqCst), 1);
        tasks.stop_and_join().await;
    }
}

#[tokio::test]
async fn permission_request_replies_after_proceed_without_waiting_for_the_person() {
    let tasks = Tasks::default();
    let (launcher, mut reader) = fixture();
    let (answer, ()) = timeout(LIMIT, async {
        tokio::join!(ask(launcher.clone(), &tasks), async {
            setup(&mut reader, Reply::Prompting).await;
            assert!(matches!(
                read_frame(&mut reader, REQUEST_MAX).await.unwrap(),
                Request::Proceed
            ));
            // Deliberately keep the reader alive without an answer.
        })
    })
    .await
    .unwrap();
    assert_eq!(answer.state, State::NotRequested);
    assert_eq!(launcher.life.kills.load(Ordering::SeqCst), 0);
    tasks.stop_and_join().await;
}

#[tokio::test]
async fn two_permission_request_presses_share_one_reader_while_it_waits() {
    let tasks = Tasks::default();
    let (launcher, mut reader) = fixture();
    let (answer, ()) = timeout(LIMIT, async {
        tokio::join!(ask(launcher.clone(), &tasks), async {
            setup(&mut reader, Reply::Prompting).await;
            assert!(matches!(
                read_frame(&mut reader, REQUEST_MAX).await.unwrap(),
                Request::Proceed
            ));
        })
    })
    .await
    .unwrap();
    let duplicate = timeout(LIMIT, ask(launcher.clone(), &tasks)).await.unwrap();
    assert_eq!(answer.state, State::NotRequested);
    assert_eq!(duplicate.state, answer.state);
    assert_eq!(launcher.life.launches.load(Ordering::SeqCst), 1);
    tasks.stop_and_join().await;
}

/// The person answers and Alfonso's window comes to the front in the same
/// moment, so its next request can arrive before the first reader has ended.
#[tokio::test(start_paused = true)]
async fn a_request_right_after_the_answer_gets_the_answer() {
    let tasks = Tasks::default();
    let (first, mut reader) = fixture();
    let (answer, ()) = tokio::join!(ask(first.clone(), &tasks), async {
        setup(&mut reader, Reply::Prompting).await;
        assert!(matches!(
            read_frame(&mut reader, REQUEST_MAX).await.unwrap(),
            Request::Proceed
        ));
    });
    assert_eq!(answer.state, State::NotRequested);
    let granted = || Reply::Setup {
        status: PermissionStatus::Granted,
    };
    let (second, mut next_reader) = fixture();
    let (answer, (), ()) = tokio::join!(
        ask(second.clone(), &tasks),
        async {
            tokio::time::sleep(ENDING / 2).await;
            write_frame(&mut reader, &granted(), REPLY_MAX)
                .await
                .unwrap();
        },
        setup(&mut next_reader, granted())
    );
    assert_eq!(answer.state, State::Granted);
    assert_eq!(first.life.reaps.load(Ordering::SeqCst), 1);
    tasks.stop_and_join().await;
}

#[tokio::test]
async fn permission_request_teardown_kills_and_reaps_the_unanswered_reader() {
    #[cfg(not(target_os = "macos"))]
    let mut planes = crate::isolated_test_planes(&Arc::new(crate::HealthState::new()));
    #[cfg(not(target_os = "macos"))]
    let tasks = planes.permission_requests.insert(Arc::default()).clone();
    #[cfg(target_os = "macos")]
    let tasks = Tasks::default();
    let (launcher, mut reader) = fixture();
    let (answer, ()) = tokio::join!(ask(launcher.clone(), &tasks), async {
        setup(&mut reader, Reply::Prompting).await;
        assert!(matches!(
            read_frame(&mut reader, REQUEST_MAX).await.unwrap(),
            Request::Proceed
        ));
    });
    assert_eq!(answer.state, State::NotRequested);
    // The test clock must not have to reach the prompt deadline for shutdown.
    #[cfg(not(target_os = "macos"))]
    timeout(
        LIMIT,
        crate::ShutdownTeardown::new(&planes, None, None, None).run_or_join(),
    )
    .await
    .unwrap();
    #[cfg(target_os = "macos")]
    timeout(LIMIT, tasks.stop_and_join()).await.unwrap();
    assert_eq!(launcher.life.kills.load(Ordering::SeqCst), 1);
    assert_eq!(launcher.life.reaps.load(Ordering::SeqCst), 1);
    let result: io::Result<Request> = read_frame(&mut reader, REQUEST_MAX).await;
    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
}

#[tokio::test(start_paused = true)]
async fn permission_request_reaps_the_reader_at_the_existing_park_limit() {
    let tasks = Tasks::default();
    let (launcher, mut reader) = fixture();
    let (answer, ()) = tokio::join!(ask(launcher.clone(), &tasks), async {
        setup(&mut reader, Reply::Prompting).await;
        assert!(matches!(
            read_frame(&mut reader, REQUEST_MAX).await.unwrap(),
            Request::Proceed
        ));
    });
    assert_eq!(answer.state, State::NotRequested);
    let start = Instant::now();
    let park_limit = Duration::from_millis(crate::budgets::CONSENT_PARK_LIMIT_MS);
    let result: io::Result<Request> =
        timeout(park_limit + LIMIT, read_frame(&mut reader, REQUEST_MAX))
            .await
            .unwrap();
    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
    assert_eq!(start.elapsed(), park_limit);
    assert_eq!(launcher.life.reaps.load(Ordering::SeqCst), 1);
    tasks.stop_and_join().await;
}
