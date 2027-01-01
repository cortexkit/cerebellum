use super::*;
use std::{sync::Condvar, thread::ThreadId};
use tokio::sync::Notify;

#[derive(Default)]
pub(crate) struct Fake {
    pub(crate) calls: Mutex<Vec<u8>>,
    pub(crate) sessions: Mutex<Vec<(u8, &'static str, ThreadId)>>,
    pub(crate) statuses: Mutex<Vec<Vec<Token>>>,
    pub(crate) status_failure: AtomicBool,
    pub(crate) status_block: Option<Arc<Block>>,
}

pub(crate) enum Request {
    Read(u8),
    Block(u8, Arc<Block>),
    Fail,
    Panic,
}

struct Session<'a>(&'a Fake, u8);

impl Drop for Session<'_> {
    fn drop(&mut self) {
        self.0.record(self.1, "drop");
    }
}

impl Fake {
    fn record(&self, id: u8, event: &'static str) {
        self.sessions
            .lock()
            .unwrap()
            .push((id, event, std::thread::current().id()));
    }
}

impl Source for Fake {
    type Request = Request;
    type Reply = u8;
    type Status = Vec<Token>;
    type Error = ();

    fn request(&self, request: Request) -> Result<u8, ()> {
        let (id, block) = match request {
            Request::Read(id) => (id, None),
            Request::Block(id, block) => (id, Some(block)),
            Request::Fail => return Err(()),
            Request::Panic => panic!("fake source failed on its worker"),
        };
        self.calls.lock().unwrap().push(id);
        self.record(id, "open");
        let _session = Session(self, id);
        self.record(id, "use");
        if let Some(block) = block {
            block.wait();
        }
        Ok(id)
    }

    fn status(&self, tokens: &'static [Token]) -> Result<Vec<Token>, ()> {
        self.statuses.lock().unwrap().push(tokens.to_vec());
        if let Some(block) = &self.status_block {
            block.wait();
        }
        if self.status_failure.load(Ordering::SeqCst) {
            Err(())
        } else {
            Ok(tokens.to_vec())
        }
    }
}

#[derive(Default)]
pub(crate) struct Block {
    pub(crate) started: Notify,
    released: Mutex<bool>,
    changed: Condvar,
}

impl Block {
    fn wait(&self) {
        self.started.notify_one();
        let mut released = self.released.lock().unwrap();
        while !*released {
            released = self.changed.wait(released).unwrap();
        }
    }

    fn release(&self) {
        *self.released.lock().unwrap() = true;
        self.changed.notify_all();
    }
}

// Unblock workers even if an assertion fails, so the runtime can shut down.
pub(crate) struct Release(pub(crate) Arc<Block>);

impl Drop for Release {
    fn drop(&mut self) {
        self.0.release();
    }
}

pub(crate) fn block() -> (Arc<Block>, Release) {
    let block = Arc::new(Block::default());
    (block.clone(), Release(block))
}

pub(crate) fn stop_poll() -> Duration {
    STOP_POLL
}
