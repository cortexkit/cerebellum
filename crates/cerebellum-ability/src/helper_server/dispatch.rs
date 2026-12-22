use std::{
    io::{self, ErrorKind},
    sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError},
    thread,
    time::{Duration, Instant},
};

use serde_json::Value;

use crate::{page::ScopeChoice, Token};

use super::{
    choices::choice_page,
    framing::{discard_input, is_timeout, read_request, write_reply, Incoming, IDLE_BACKSTOP},
    ErrorCode, PermissionStatus, Reply, Request, TokenStatus, Transport,
};

/// Leave time for the helper's timeout frame to reach the host before its
/// 10-second source deadline. The host can still expire sooner across requests.
pub const STORE_LIMIT: Duration = Duration::from_secs(8);
const COMPLETION_POLL: Duration = Duration::from_millis(25);

pub trait Clock {
    fn now(&self) -> Instant;

    fn recv_until<T>(&self, rx: &Receiver<T>, deadline: Instant) -> Result<T, RecvTimeoutError> {
        rx.recv_timeout(deadline.saturating_duration_since(self.now()))
    }
}

pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }
}

pub enum Setup {
    Decided(PermissionStatus),
    Prompting,
}

/// All methods run in sequence on the same thread. Only `proceed` may enter a
/// system permission request API. Bounded methods can also use their deadline
/// to constrain the work they do inside that thread.
pub trait Store: 'static {
    /// Only the PIM helper compiled with `organizer_changes_reviewed` accepts
    /// `inspect`. Other stores accept only the standard helper requests.
    #[cfg(any(organizer_changes_reviewed, test))]
    const SUPPORTS_INSPECT: bool = false;

    #[cfg(any(organizer_changes_reviewed, test))]
    fn inspect(
        &mut self,
        _request: super::pim_changes::PimChangeRequest,
        _deadline: Instant,
    ) -> super::pim_changes::InspectReply {
        super::pim_changes::InspectReply::Refused {
            code: super::pim_changes::ChangeRefusal::HelperUnavailable,
        }
    }

    fn status(
        &mut self,
        tokens: &[Token],
        deadline: Instant,
    ) -> Result<Vec<TokenStatus>, ErrorCode>;
    fn setup(&mut self, token: Token, deadline: Instant) -> Result<Setup, ErrorCode>;
    /// Return the raw, unsorted choices, including their accounts. `saved` are
    /// address ids already granted, which a store that picks addresses always
    /// lists.
    fn choices(
        &mut self,
        token: Token,
        saved: &[String],
        deadline: Instant,
    ) -> Result<Vec<ScopeChoice>, ErrorCode>;
    fn call(
        &mut self,
        token: Token,
        op: &str,
        args: &Value,
        scope: &Value,
        deadline: Instant,
    ) -> Result<Value, ErrorCode>;
    fn proceed(&mut self, token: Token) -> Result<PermissionStatus, ErrorCode>;
}

pub struct Server<T, C, F, S, P> {
    transport: T,
    clock: C,
    build_commit: String,
    store: F,
    check_self: S,
    check_peer: P,
}

impl<T: Transport, C: Clock, F, S, P> Server<T, C, F, S, P> {
    /// The self check supplies the identity used to verify the peer. Neither
    /// check runs until hello is sent. The store factory runs only after a
    /// verified request needs the store, and runs on the store thread.
    pub fn new<I, B>(
        transport: T,
        clock: C,
        build_commit: String,
        store: F,
        check_self: S,
        check_peer: P,
    ) -> Self
    where
        F: FnOnce() -> B,
        B: Store,
        S: FnOnce() -> Option<I>,
        P: FnOnce(&T, I) -> bool,
    {
        Self {
            transport,
            clock,
            build_commit,
            store,
            check_self,
            check_peer,
        }
    }

    /// Run one session. EOF, bad frames and transport failures end it silently.
    pub fn serve<I, B>(self)
    where
        F: FnOnce() -> B + Send + 'static,
        B: Store,
        S: FnOnce() -> Option<I>,
        P: FnOnce(&T, I) -> bool,
    {
        let _ = self.run();
    }

    fn run<I, B>(self) -> io::Result<()>
    where
        F: FnOnce() -> B + Send + 'static,
        B: Store,
        S: FnOnce() -> Option<I>,
        P: FnOnce(&T, I) -> bool,
    {
        let Self {
            mut transport,
            clock,
            build_commit,
            store,
            check_self,
            check_peer,
        } = self;
        write_reply(&mut transport, &Reply::Hello { build_commit })?;
        if !check_self().is_some_and(|identity| check_peer(&transport, identity)) {
            write_reply(
                &mut transport,
                &Reply::Error {
                    code: ErrorCode::HelperUnverified,
                },
            )?;
            return discard_input(&mut transport, &clock);
        }

        let mut worker = Worker::new(store)?;
        loop {
            let idle = clock.now() + IDLE_BACKSTOP;
            #[cfg(any(organizer_changes_reviewed, test))]
            let inspect = B::SUPPORTS_INSPECT;
            #[cfg(not(any(organizer_changes_reviewed, test)))]
            let inspect = false;
            let request = read_request(&mut transport, &clock, Some(idle), inspect)?;
            let setup = match request {
                Incoming::Read(Request::Setup { token }) => Some(token),
                _ => None,
            };
            let reply = worker.request(request, &clock);
            let prompting = matches!(reply, Reply::Prompting);
            write_reply(&mut transport, &reply)?;
            if prompting {
                let token = setup.expect("only setup can prompt");
                if !matches!(
                    read_request(&mut transport, &clock, None, false)?,
                    Incoming::Read(Request::Proceed)
                ) {
                    // This is a one-request-at-a-time channel: only Proceed may
                    // follow Prompting on the same exchange.
                    return Ok(());
                }
                let reply = worker.proceed(token, &mut transport, &clock)?;
                write_reply(&mut transport, &reply)?;
            }
        }
    }
}

enum Job {
    Bounded(Incoming, Instant),
    Proceed(Token),
}

struct Work {
    job: Job,
    reply: Sender<Reply>,
}

struct Worker {
    jobs: Sender<Work>,
    abandoned: Option<Receiver<Reply>>,
}

impl Worker {
    fn new<B: Store>(factory: impl FnOnce() -> B + Send + 'static) -> io::Result<Self> {
        let (jobs, requests) = mpsc::channel::<Work>();
        // Do not join on server exit: a permission or store API may be stuck.
        thread::Builder::new().spawn(move || {
            let Ok(first) = requests.recv() else {
                return;
            };
            let mut store = factory();
            for Work { job, reply } in std::iter::once(first).chain(requests) {
                let result = match job {
                    Job::Bounded(request, deadline) => dispatch(&mut store, request, deadline),
                    Job::Proceed(token) => {
                        store.proceed(token).map(|status| Reply::Setup { status })
                    }
                };
                let _ = reply.send(result.unwrap_or_else(error_reply));
            }
        })?;
        Ok(Self {
            jobs,
            abandoned: None,
        })
    }

    fn start(&self, job: Job) -> Result<Receiver<Reply>, ErrorCode> {
        let (reply, result) = mpsc::channel();
        self.jobs
            .send(Work { job, reply })
            .map_err(|_| ErrorCode::AbilitySourceFailed)?;
        Ok(result)
    }

    fn request(&mut self, request: Incoming, clock: &impl Clock) -> Reply {
        if let Some(abandoned) = &self.abandoned {
            if matches!(abandoned.try_recv(), Err(TryRecvError::Empty)) {
                return error_reply(ErrorCode::AbilitySourceTimeout);
            }
            self.abandoned = None;
        }
        if matches!(request, Incoming::Read(Request::Proceed)) {
            return error_reply(ErrorCode::AbilitySourceFailed);
        }
        let deadline = clock.now() + STORE_LIMIT;
        let result = match self.start(Job::Bounded(request, deadline)) {
            Ok(result) => result,
            Err(code) => return error_reply(code),
        };
        match clock.recv_until(&result, deadline) {
            Ok(reply) if clock.now() < deadline => reply,
            Ok(_) => error_reply(ErrorCode::AbilitySourceTimeout),
            Err(RecvTimeoutError::Disconnected) => error_reply(ErrorCode::AbilitySourceFailed),
            Err(RecvTimeoutError::Timeout) => {
                self.abandoned = Some(result);
                error_reply(ErrorCode::AbilitySourceTimeout)
            }
        }
    }

    fn proceed(
        &self,
        token: Token,
        transport: &mut impl Transport,
        clock: &impl Clock,
    ) -> io::Result<Reply> {
        let result = match self.start(Job::Proceed(token)) {
            Ok(result) => result,
            Err(code) => return Ok(error_reply(code)),
        };
        loop {
            match clock.recv_until(&result, clock.now() + COMPLETION_POLL) {
                Ok(reply) => return Ok(reply),
                Err(RecvTimeoutError::Disconnected) => {
                    return Ok(error_reply(ErrorCode::AbilitySourceFailed));
                }
                Err(RecvTimeoutError::Timeout) => {}
            }
            // Until the decision, there is no legal next request. Read only
            // enough to detect EOF or a peer departing from that ordering.
            match transport.read(&mut [0], clock.now() + COMPLETION_POLL) {
                Ok(0) => return Err(ErrorKind::UnexpectedEof.into()),
                Ok(_) => return Err(ErrorKind::InvalidData.into()),
                Err(error) if is_timeout(&error) || error.kind() == ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
    }
}

fn dispatch(
    store: &mut impl Store,
    request: Incoming,
    deadline: Instant,
) -> Result<Reply, ErrorCode> {
    #[cfg(not(any(organizer_changes_reviewed, test)))]
    let Incoming::Read(request) = request;
    #[cfg(any(organizer_changes_reviewed, test))]
    let request = match request {
        Incoming::Read(request) => request,
        Incoming::Inspect(request) => {
            let value = serde_json::to_value(store.inspect(request, deadline))
                .map_err(|_| ErrorCode::AbilitySourceFailed)?;
            return Ok(Reply::Result { value });
        }
    };
    match request {
        Request::Status { tokens } => store
            .status(&tokens, deadline)
            .map(|tokens| Reply::Status { tokens }),
        Request::Setup { token } => store.setup(token, deadline).map(|setup| match setup {
            Setup::Decided(status) => Reply::Setup { status },
            Setup::Prompting => Reply::Prompting,
        }),
        Request::Choices {
            token,
            key,
            limit,
            cursor,
            saved,
        } => choice_page(token, &key, limit, cursor.as_deref(), || {
            store.choices(token, &saved, deadline)
        })
        .map(|value| Reply::Result { value }),
        Request::Call {
            token,
            op,
            args,
            scope,
        } => store
            .call(token, &op, &args, &scope, deadline)
            .map(|value| Reply::Result { value }),
        Request::Proceed => Err(ErrorCode::AbilitySourceFailed),
    }
}

fn error_reply(code: ErrorCode) -> Reply {
    Reply::Error { code }
}

#[cfg(test)]
mod inspect_tests {
    use super::*;
    use crate::helper_server::{framing::decode_request, pim_changes::*};

    const INSPECT: &[u8] = br#"{"method":"inspect","token":"cap/reminders.read@1","op":"reminders.complete","args":{"list":"picked","id":"task","revision":"old"},"scope":{"list":["picked"]}}"#;

    struct Fixture(Instant);

    impl Store for Fixture {
        const SUPPORTS_INSPECT: bool = true;

        fn inspect(&mut self, request: PimChangeRequest, deadline: Instant) -> InspectReply {
            assert_eq!(deadline, self.0 + Duration::from_secs(8));
            let (change, scope) = request.decode().unwrap();
            assert_eq!(change.place(), "picked");
            assert!(scope.contains("picked"));
            InspectReply::Refused {
                code: ChangeRefusal::ItemNotFound,
            }
        }

        fn status(&mut self, _: &[Token], _: Instant) -> Result<Vec<TokenStatus>, ErrorCode> {
            panic!("unexpected status")
        }
        fn setup(&mut self, _: Token, _: Instant) -> Result<Setup, ErrorCode> {
            panic!("unexpected setup")
        }
        fn choices(
            &mut self,
            _: Token,
            _: &[String],
            _: Instant,
        ) -> Result<Vec<ScopeChoice>, ErrorCode> {
            panic!("unexpected choices")
        }
        fn call(
            &mut self,
            _: Token,
            _: &str,
            _: &Value,
            _: &Value,
            _: Instant,
        ) -> Result<Value, ErrorCode> {
            panic!("inspect must not go through the reader call")
        }
        fn proceed(&mut self, _: Token) -> Result<PermissionStatus, ErrorCode> {
            panic!("unexpected permission prompt")
        }
    }

    struct FixedClock(Instant);
    impl Clock for FixedClock {
        fn now(&self) -> Instant {
            self.0
        }
    }

    #[test]
    fn inspect_uses_the_bounded_worker_and_existing_result_envelope() {
        let now = Instant::now();
        let mut worker = Worker::new(move || Fixture(now)).unwrap();
        let request = decode_request(INSPECT, Fixture::SUPPORTS_INSPECT).unwrap();
        let reply = worker.request(request, &FixedClock(now));
        assert_eq!(
            serde_json::to_value(reply).unwrap(),
            serde_json::json!({
                "type": "result", "value": {"status": "refused", "code": "item_not_found"}
            })
        );
    }

    #[test]
    fn reader_grammar_rejects_inspect_and_call_cannot_dispatch_it() {
        assert!(decode_request(INSPECT, false).is_err());
        assert!(decode_request(br#"{"method":"inspect","method":"inspect","token":"cap/calendar.read@1","op":"events.delete","args":{},"scope":{}}"#, true).is_err());
        assert!(matches!(decode_request(br#"{"method":"call","token":"cap/calendar.read@1","op":"events.delete","args":{},"scope":{}}"#, true).unwrap(), Incoming::Read(Request::Call { .. })));
        assert!(crate::validate_args(
            Token::Calendar,
            "events.delete",
            &serde_json::json!({
                "calendar": "a", "id": "e", "revision": "r"
            })
        )
        .is_err());
    }
}
