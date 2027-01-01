use super::*;
use tokio::sync::{mpsc, oneshot};

pub type Open = oneshot::Sender<mpsc::UnboundedReceiver<Result<BucketItem, Error>>>;

pub struct FakeBus {
    state: watch::Receiver<ConnectionState>,
    replacements: watch::Receiver<u64>,
    opens: mpsc::UnboundedSender<Open>,
}

pub struct Driver {
    pub state: watch::Sender<ConnectionState>,
    #[cfg_attr(
        not(test),
        allow(dead_code, reason = "the sender keeps the replacement channel open")
    )]
    pub(super) replacements: watch::Sender<u64>,
    pub opens: mpsc::UnboundedReceiver<Open>,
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
pub type Dial = oneshot::Sender<Result<Connection, ()>>;

pub fn shared() -> (SharedBus<FakeBus>, mpsc::UnboundedReceiver<Dial>) {
    let (asked, asks) = mpsc::unbounded_channel();
    let shared = SharedBus::with_dial(move || {
        let (send, receive) = oneshot::channel();
        asked.send(send).unwrap();
        async { receive.await.unwrap() }
    });
    (shared, asks)
}

pub fn connect(dial: Dial) -> Driver {
    let (client, driver) = FakeBus::connected();
    let changes = client.replacements();
    let state = client.state();
    assert!(dial.send(Ok((client, changes, state))).is_ok());
    driver
}

pub fn open(request: Open) -> mpsc::UnboundedSender<Result<BucketItem, Error>> {
    let (send, rx) = mpsc::unbounded_channel();
    request.send(rx).unwrap();
    send
}
