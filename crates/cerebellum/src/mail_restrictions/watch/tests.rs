use std::{
    sync::Arc,
    task::{Context, Poll, Waker},
    time::Duration,
};

use tokio::{
    sync::{mpsc, oneshot},
    time::advance,
};

use super::*;

async fn watch_dials(
    bus: &SharedBus<FakeBus>,
    triggers: Option<&Triggers>,
    initial_retry: Option<Duration>,
    mut watching: impl AsyncFnMut(Arc<FakeBus>),
) {
    let mut dials = WatchDials::new(bus, triggers, initial_retry);
    loop {
        watching(dials.next().await).await;
    }
}

pub(in crate::mail_restrictions) type Open =
    oneshot::Sender<mpsc::UnboundedReceiver<Result<BucketItem, Error>>>;

pub(in crate::mail_restrictions) struct FakeBus {
    state: watch::Receiver<ConnectionState>,
    replacements: watch::Receiver<u64>,
    opens: mpsc::UnboundedSender<Open>,
}

pub(in crate::mail_restrictions) struct Driver {
    pub(in crate::mail_restrictions) state: watch::Sender<ConnectionState>,
    replacements: watch::Sender<u64>,
    pub(in crate::mail_restrictions) opens: mpsc::UnboundedReceiver<Open>,
}

impl FakeBus {
    fn connected() -> (Self, Driver) {
        let (state_tx, state) = watch::channel(ConnectionState::Connected);
        let (replacements_tx, replacements) = watch::channel(0);
        let (opens_tx, opens) = mpsc::unbounded_channel();
        (
            Self {
                state,
                replacements,
                opens: opens_tx,
            },
            Driver {
                state: state_tx,
                replacements: replacements_tx,
                opens,
            },
        )
    }
}

impl Bus for FakeBus {
    fn state(&self) -> watch::Receiver<ConnectionState> {
        self.state.clone()
    }

    fn replacements(&self) -> watch::Receiver<u64> {
        self.replacements.clone()
    }

    async fn open(&self) -> Result<impl Markers + Send, Error> {
        let (send, receive) = oneshot::channel();
        self.opens.send(send).unwrap();
        Ok(Scripted(receive.await.unwrap()))
    }
}

struct Scripted(mpsc::UnboundedReceiver<Result<BucketItem, Error>>);

impl Markers for Scripted {
    async fn next_item(&mut self) -> Result<BucketItem, Error> {
        self.0
            .recv()
            .await
            .unwrap_or_else(|| Err(Error::Transport("watch ended".into())))
    }
}

type Connection = (
    FakeBus,
    watch::Receiver<u64>,
    watch::Receiver<ConnectionState>,
);
pub(in crate::mail_restrictions) type Dial = oneshot::Sender<Result<Connection, ()>>;

pub(in crate::mail_restrictions) fn shared() -> (SharedBus<FakeBus>, mpsc::UnboundedReceiver<Dial>)
{
    let (asked, asks) = mpsc::unbounded_channel();
    let shared = SharedBus::with_dial(move || {
        let (send, receive) = oneshot::channel();
        asked.send(send).unwrap();
        async { receive.await.unwrap() }
    });
    (shared, asks)
}

pub(in crate::mail_restrictions) fn connect(dial: Dial) -> Driver {
    let (client, driver) = FakeBus::connected();
    let changes = client.replacements();
    let state = client.state();
    assert!(dial.send(Ok((client, changes, state))).is_ok());
    driver
}

pub(in crate::mail_restrictions) fn open(
    request: Open,
) -> mpsc::UnboundedSender<Result<BucketItem, Error>> {
    let (send, rx) = mpsc::unbounded_channel();
    request.send(rx).unwrap();
    send
}

#[tokio::test(start_paused = true)]
async fn opens_before_refresh_and_closes_on_loss_before_refreshing_again() {
    let (bus, mut dials) = shared();
    let (report, mut updates) = mpsc::unbounded_channel();
    let mut work = Box::pin(watch(&bus, None, |change| report.send(change).unwrap()));
    drive(work.as_mut());
    let mut driver = connect(dials.try_recv().unwrap());
    tokio::task::yield_now().await;
    drive(work.as_mut());
    assert!(
        updates.try_recv().is_err(),
        "an open request is not an open watch"
    );
    let items = open(driver.opens.try_recv().unwrap());
    drive(work.as_mut());
    assert_eq!(updates.try_recv(), Ok(Update::Opened));

    let put = |key: &str, value: &str| {
        Ok(BucketItem::Put {
            key: key.into(),
            revision: 1,
            value: value.as_bytes().to_vec().into(),
        })
    };
    items.send(put("catalog.install", "not Mail")).unwrap();
    items
        .send(put("mail", r#"{"generation":1,"incarnation":"old"}"#))
        .unwrap();
    items
        .send(put("mail", r#"{"generation":1,"incarnation":"old"}"#))
        .unwrap();
    items
        .send(put("mail", r#"{"generation":1,"incarnation":"new"}"#))
        .unwrap();
    items
        .send(Ok(BucketItem::Delete {
            key: "mail".into(),
            revision: 2,
        }))
        .unwrap();
    items
        .send(Err(Error::BucketReset {
            bucket: "entorhinal.changes".into(),
        }))
        .unwrap();
    drive(work.as_mut());
    assert_eq!(updates.try_recv(), Ok(Update::MarkerChanged));
    assert_eq!(updates.try_recv(), Ok(Update::MarkerChanged));
    assert_eq!(updates.try_recv(), Ok(Update::KeyDeleted));
    assert_eq!(updates.try_recv(), Ok(Update::Reset));
    assert!(updates.try_recv().is_err());
    assert!(
        driver.opens.try_recv().is_err(),
        "a reset can keep the watch open"
    );

    items.send(Ok(BucketItem::Missing)).unwrap();
    drive(work.as_mut());
    assert_eq!(updates.try_recv(), Ok(Update::Closed));
    advance(RETRY_DELAY).await;
    drive(work.as_mut());
    let _items = open(driver.opens.try_recv().unwrap());
    drive(work.as_mut());
    assert_eq!(updates.try_recv(), Ok(Update::Opened));

    driver
        .state
        .send_replace(ConnectionState::Reconnecting { since_unix_ms: 1 });
    drive(work.as_mut());
    assert_eq!(updates.try_recv(), Ok(Update::Closed));
    assert!(driver.opens.try_recv().is_err());
    driver.state.send_replace(ConnectionState::Connected);
    drive(work.as_mut());
    let _items = open(driver.opens.try_recv().unwrap());
    drive(work.as_mut());
    assert_eq!(updates.try_recv(), Ok(Update::Opened));
    driver.replacements.send_replace(1);
    drive(work.as_mut());
    assert_eq!(updates.try_recv(), Ok(Update::Closed));
    let _items = open(driver.opens.try_recv().unwrap());
    drive(work.as_mut());
    assert_eq!(updates.try_recv(), Ok(Update::Opened));
    assert!(
        dials.try_recv().is_err(),
        "ordinary loss stays inside the SDK connection"
    );
    drop(work);
    assert_eq!(
        updates.try_recv(),
        Ok(Update::Closed),
        "canceling the task closes authority"
    );
}

fn drive<F: Future<Output = ()> + ?Sized>(work: std::pin::Pin<&mut F>) {
    assert_eq!(
        work.poll(&mut Context::from_waker(Waker::noop())),
        Poll::Pending
    );
}

#[tokio::test(start_paused = true)]
async fn k4_quiet_mail_initial_retry_joins_the_install_watch_without_a_wake() {
    let (bus, mut dials) = shared();
    let triggers = Triggers::default();
    let (install_joined, mut installs) = mpsc::unbounded_channel();
    let install = watch_dials(&bus, Some(&triggers), None, async |_| {
        install_joined.send(()).unwrap();
        std::future::pending::<()>().await;
    });
    let (report, mut updates) = mpsc::unbounded_channel();
    let mail = watch(&bus, Some(&triggers), |change| report.send(change).unwrap());
    tokio::pin!(install, mail);
    drive(install.as_mut());
    drive(mail.as_mut());
    assert!(dials.try_recv().unwrap().send(Err(())).is_ok());
    tokio::task::yield_now().await;
    drive(install.as_mut());
    drive(mail.as_mut());
    assert!(dials.try_recv().is_err());

    advance(RETRY_DELAY).await;
    drive(install.as_mut());
    assert!(dials.try_recv().is_err(), "install must not dial by timer");
    drive(mail.as_mut());
    let mut driver = connect(dials.try_recv().unwrap());
    tokio::task::yield_now().await;
    drive(install.as_mut());
    assert_eq!(installs.try_recv(), Ok(()), "install joined Mail's dial");
    drive(mail.as_mut());
    let _markers = open(driver.opens.try_recv().unwrap());
    drive(mail.as_mut());
    assert_eq!(updates.try_recv(), Ok(Update::Opened));
    assert!(dials.try_recv().is_err());
}

#[tokio::test(start_paused = true)]
async fn k4_install_wake_during_failed_dial_is_not_lost() {
    let (bus, mut dials) = shared();
    let triggers = Triggers::default();
    let install = watch_dials(&bus, Some(&triggers), None, async |_| {
        std::future::pending::<()>().await;
    });
    tokio::pin!(install);
    drive(install.as_mut());
    let first = dials.try_recv().unwrap();
    triggers.wake_connection();
    assert!(first.send(Err(())).is_ok());
    tokio::task::yield_now().await;
    drive(install.as_mut());
    let _driver = connect(
        dials
            .try_recv()
            .expect("wake during first dial authorizes one retry"),
    );
    tokio::task::yield_now().await;
    drive(install.as_mut());
    assert!(dials.try_recv().is_err());
}

#[tokio::test(start_paused = true)]
async fn k4_wake_cannot_replace_an_already_ended_replacement_in_either_order() {
    for mail_first in [false, true] {
        let (bus, mut dials) = shared();
        let triggers = Triggers::default();
        let (report, mut updates) = mpsc::unbounded_channel();
        let mail = watch(&bus, Some(&triggers), |change| report.send(change).unwrap());
        let install = watch_dials(&bus, Some(&triggers), None, async |client: Arc<FakeBus>| {
            let mut changes = client.replacements();
            while changes.changed().await.is_ok() {}
        });
        tokio::pin!(mail, install);
        drive(mail.as_mut());
        drive(install.as_mut());
        let first = connect(dials.try_recv().unwrap());
        tokio::task::yield_now().await;
        drive(mail.as_mut());
        drive(install.as_mut());

        triggers.wake_connection(); // Both still on connection 1.
        drop(first);
        triggers.wake_connection(); // Neither reader has registered after the end.
        drive(mail.as_mut());
        drive(install.as_mut());
        assert_eq!(updates.try_recv(), Ok(Update::Closed));
        advance(RETRY_DELAY * 2).await;
        drive(mail.as_mut());
        drive(install.as_mut());
        assert!(
            dials.try_recv().is_err(),
            "neither a wake before registration nor a timer can redial"
        );

        triggers.wake_connection();
        let (mut leading, mut paused): (_, std::pin::Pin<&mut dyn Future<Output = ()>>) =
            if mail_first {
                (
                    mail.as_mut() as std::pin::Pin<&mut dyn Future<Output = ()>>,
                    install.as_mut(),
                )
            } else {
                (
                    install.as_mut() as std::pin::Pin<&mut dyn Future<Output = ()>>,
                    mail.as_mut(),
                )
            };
        drive(leading.as_mut());
        let second = connect(dials.try_recv().unwrap());
        tokio::task::yield_now().await;
        drive(leading.as_mut());
        drop(second);
        drive(leading.as_mut());
        drive(paused.as_mut());
        assert!(
            dials.try_recv().is_err(),
            "the shared wake named connection 1, not 2"
        );

        triggers.wake_connection();
        drive(paused.as_mut());
        let _third = connect(
            dials
                .try_recv()
                .expect("a wake after connection 2 authorizes a dial"),
        );
        drive(leading.as_mut());
        assert!(dials.try_recv().is_err());
    }
}

#[tokio::test(start_paused = true)]
async fn k4_either_reader_joins_a_live_replacement_after_missing_its_wake() {
    use std::pin::Pin;
    type Watcher<'a> = Pin<&'a mut dyn Future<Output = ()>>;
    for mail_first in [false, true] {
        let (bus, mut dials) = shared();
        let triggers = Triggers::default();
        let (report, mut updates) = mpsc::unbounded_channel();
        let (installed, mut installs) = mpsc::unbounded_channel();
        let mail = watch(&bus, Some(&triggers), |change| report.send(change).unwrap());
        let install = watch_dials(&bus, Some(&triggers), None, async |client: Arc<FakeBus>| {
            installed.send(()).unwrap();
            let mut changes = client.replacements();
            while changes.changed().await.is_ok() {}
        });
        tokio::pin!(mail, install);
        drive(mail.as_mut());
        drive(install.as_mut());
        let first = connect(dials.try_recv().unwrap());
        tokio::task::yield_now().await;
        drive(mail.as_mut());
        drive(install.as_mut());
        assert_eq!(installs.try_recv(), Ok(()));
        drop(first);

        let (mut leading, mut paused): (Watcher<'_>, Watcher<'_>) = if mail_first {
            (mail.as_mut(), install.as_mut())
        } else {
            (install.as_mut(), mail.as_mut())
        };
        drive(leading.as_mut());
        triggers.wake_connection();
        drive(leading.as_mut());
        let mut second = connect(dials.try_recv().unwrap());
        tokio::task::yield_now().await;
        drive(leading.as_mut());
        // The paused reader is only now observing the old end. It discards
        // the wake, but can join the live connection without another dial.
        drive(paused.as_mut());
        assert_eq!(installs.try_recv(), Ok(()));
        let _markers = open(second.opens.try_recv().unwrap());
        drive(leading.as_mut());
        drive(paused.as_mut());
        assert_eq!(updates.try_recv(), Ok(Update::Closed));
        assert_eq!(updates.try_recv(), Ok(Update::Opened));
        assert!(dials.try_recv().is_err());
    }
}
