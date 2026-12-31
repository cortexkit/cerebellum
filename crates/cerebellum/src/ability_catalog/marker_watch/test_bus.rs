use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

use tokio::sync::mpsc;

use super::*;

pub(in crate::ability_catalog) async fn isolate_watch_refusal<T>(
    future: impl Future<Output = T>,
) -> T {
    TEST_LAST_REFUSAL.scope(Default::default(), future).await
}

#[derive(Clone)]
pub(in crate::ability_catalog) struct FakeBus {
    state: watch::Receiver<ConnectionState>,
    replacements: watch::Receiver<u64>,
    opened: mpsc::UnboundedSender<Option<Delivery>>,
    refuse: Arc<AtomicBool>,
}

pub(in crate::ability_catalog) struct Driver {
    pub state: watch::Sender<ConnectionState>,
    pub replacements: watch::Sender<u64>,
    pub opened: mpsc::UnboundedReceiver<Option<Delivery>>,
    pub refuse: Arc<AtomicBool>,
}

pub(in crate::ability_catalog) struct Delivery(mpsc::UnboundedSender<Result<BucketItem, BusError>>);

impl Delivery {
    pub fn put(&self, key: &str, value: &str) {
        self.send(Ok(BucketItem::Put {
            key: key.into(),
            revision: 1,
            value: value.as_bytes().to_vec().into(),
        }));
    }

    pub fn missing(&self) {
        self.send(Ok(BucketItem::Missing));
    }

    pub fn reset(&self) {
        self.send(Err(BusError::BucketReset {
            bucket: "entorhinal.changes".into(),
        }));
    }

    fn send(&self, item: Result<BucketItem, BusError>) {
        assert!(self.0.send(item).is_ok());
    }

    pub async fn closed(&self) {
        self.0.closed().await;
    }
}

impl FakeBus {
    pub fn new(refused: bool) -> (Self, Driver) {
        let (send_state, state) = watch::channel(ConnectionState::Connected);
        let (send_replacements, replacements) = watch::channel(0);
        let (opened, opens) = mpsc::unbounded_channel();
        let refuse = Arc::new(AtomicBool::new(refused));
        (
            Self {
                state,
                replacements,
                opened,
                refuse: refuse.clone(),
            },
            Driver {
                state: send_state,
                replacements: send_replacements,
                opened: opens,
                refuse,
            },
        )
    }

    pub async fn run(self, consumer: &Consumer) {
        let bus = SharedBus::with_dial(move || std::future::ready(Ok(self.dial_result())));
        run(consumer, &bus).await;
    }

    pub async fn run_after_failed_dial(self, consumer: &Consumer, dial: Arc<Notify>) {
        let failed = AtomicBool::new(false);
        let bus = SharedBus::with_dial(move || {
            dial.notify_one();
            std::future::ready(if failed.swap(true, Relaxed) {
                Ok(self.dial_result())
            } else {
                Err(())
            })
        });
        run(consumer, &bus).await;
    }

    fn dial_result(&self) -> (Self, watch::Receiver<u64>, watch::Receiver<ConnectionState>) {
        (self.clone(), self.replacements(), self.state())
    }
}

impl Bus for FakeBus {
    fn state(&self) -> watch::Receiver<ConnectionState> {
        self.state.clone()
    }

    fn replacements(&self) -> watch::Receiver<u64> {
        self.replacements.clone()
    }

    fn markers(&self) -> BoxFuture<'_, Result<Box<dyn Markers>, WatchRefusal>> {
        Box::pin(async {
            if self.refuse.load(Relaxed) {
                assert!(self.opened.send(None).is_ok());
                return Err(WatchRefusal::new(
                    "bucket.watch",
                    BusError::WatchCapacity {
                        bucket: "entorhinal.changes".into(),
                    },
                ));
            }
            let (send, receive) = mpsc::unbounded_channel();
            assert!(self.opened.send(Some(Delivery(send))).is_ok());
            Ok(Box::new(FakeMarkers(receive)) as Box<dyn Markers>)
        })
    }
}

struct FakeMarkers(mpsc::UnboundedReceiver<Result<BucketItem, BusError>>);

impl Markers for FakeMarkers {
    fn next_event(&mut self) -> BoxFuture<'_, Result<WatchEvent, WatchRefusal>> {
        Box::pin(async {
            watch_event(
                self.0
                    .recv()
                    .await
                    .unwrap_or_else(|| Err(BusError::Transport("watch closed".into()))),
            )
        })
    }
}
