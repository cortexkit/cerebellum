//! Attested service routes for the local Mail source.

use super::{ability_access, AcceptedBindFacts, ModuleError, Planes, RouteSurface};
use crate::{
    mail_address::source::{
        service::{self, GapRequest, Notice, NoticeResponse, Queue, Service, StateRequest},
        task::State,
    },
    CancelHandle, RouteBindings,
};
use cerebellum_core::{dispatch::InFlightGuard, identity::PairedDevice};
use serde_json::Value;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use subc_protocol::{Frame, FrameType, Principal, RouteTarget};
use tokio::{sync::mpsc, time::Instant};

const MAX_WATCHES: usize = 4;

pub const ADDRESSES: &str = "mail.source_addresses";
pub const STATE: &str = "mail.source_state";
pub const WATCH: &str = "mail.source_state_watch";
pub const GAP: &str = "mail.gap_seen";
pub const BATCH: &str = "mail.next_batch";
pub(crate) const PAGE_MS: u64 = 10_000;
pub(crate) const BATCH_MS: u64 = 20_000;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Operation {
    Addresses,
    State,
    Watch,
    Gap,
    Batch,
}

#[cfg(test)]
pub(crate) fn is_operation(name: &str) -> bool {
    Operation::named(name).is_some()
}

/// The one Mail operation that a CortexKit part other than Alfonso may use.
fn service_operation(principal: Option<&Principal>) -> Option<&'static str> {
    match principal {
        Some(Principal::Reserved { module_id }) if module_id == "entorhinal" => Some(ADDRESSES),
        Some(Principal::Reserved { module_id }) if module_id == "basal" => Some(BATCH),
        _ => None,
    }
}

/// Admit Fonsos and Projects and Automations to the management surface without
/// first-party membership, which would also open tools and sessions to them.
/// [`refused_method`] keeps such a route to its one operation.
pub(crate) fn bind_admitted(principal: Option<&Principal>, target: &RouteTarget) -> bool {
    service_operation(principal).is_some()
        && matches!(target, RouteTarget::ManagementSurface { module_id } if module_id == "cerebellum")
}

/// What such a route asked for, unless it's the operation it was admitted for.
/// Checked before any other handler, because one of those could apply a waiting
/// consent answer before it refuses the caller. A body that names no method
/// counts as something else.
pub(crate) fn refused_method(frame: &Frame, facts: &AcceptedBindFacts) -> Option<String> {
    if facts.surface != RouteSurface::Management || facts.scope.is_some() {
        return None;
    }
    let admitted = service_operation(facts.principal.as_ref())?;
    let body: Value = serde_json::from_slice(&frame.body).unwrap_or_default();
    let method = body["method"].as_str();
    (method != Some(admitted)).then(|| method.unwrap_or("<request without a method>").to_owned())
}

impl Operation {
    pub(super) fn named(method: &str) -> Option<Self> {
        Some(match method {
            ADDRESSES => Self::Addresses,
            STATE => Self::State,
            WATCH => Self::Watch,
            GAP => Self::Gap,
            BATCH => Self::Batch,
            _ => return None,
        })
    }

    fn admits(self, facts: &AcceptedBindFacts) -> bool {
        if facts.surface != RouteSurface::Management
            || facts.scope.is_some()
            || !ability_access::outside_agent_run(facts)
        {
            return false;
        }
        if let Some(device) = facts.paired_device {
            // The list of addresses names a person's mailboxes, so a phone
            // without the daemon's production stamp doesn't get it either.
            return device == PairedDevice::ProductionPhone
                && ability_access::is_paired_device(facts)
                && self != Self::Batch;
        }
        if ability_access::desktop_operator(facts) {
            return self != Self::Batch;
        }
        if facts.operator_app.is_some() {
            return false;
        }
        service_operation(facts.principal.as_ref()).and_then(Self::named) == Some(self)
    }
}

#[derive(Default)]
pub(crate) struct Connection {
    source: Mutex<Option<Arc<Service>>>,
    ended: tokio::sync::Notify,
    watches: Mutex<HashMap<(u16, u32, u64), usize>>,
    #[cfg(any(test, module_fixtures))]
    pub(crate) before_queue: service::TestPause,
}

impl Connection {
    #[cfg(any(test, module_fixtures))]
    pub(crate) fn picker_waiters(&self) -> usize {
        self.source
            .lock()
            .unwrap()
            .as_ref()
            .map_or(0, |source| source.picker_waiters())
    }
    pub(crate) fn install(&self, source: Service) {
        *self.source.lock().unwrap() = Some(Arc::new(source));
    }

    pub(crate) fn close(&self) {
        if let Some(source) = self.source.lock().unwrap().take() {
            source.close();
        }
        self.ended.notify_waiters();
    }

    async fn closed(&self) {
        let ended = self.ended.notified();
        tokio::pin!(ended);
        ended.as_mut().enable();
        if self.source.lock().unwrap().is_some() {
            ended.await;
        }
    }

    fn watch(&self, key: (u16, u32, u64)) -> Option<WatchSlot<'_>> {
        let mut counts = self.watches.lock().unwrap();
        let count = counts.entry(key).or_default();
        if *count >= MAX_WATCHES {
            return None;
        }
        *count += 1;
        Some(WatchSlot {
            connection: self,
            key,
        })
    }
}

struct WatchSlot<'a> {
    connection: &'a Connection,
    key: (u16, u32, u64),
}

impl Drop for WatchSlot<'_> {
    fn drop(&mut self) {
        let mut counts = self.connection.watches.lock().unwrap();
        if let Some(count) = counts.get_mut(&self.key) {
            *count -= 1;
            if *count == 0 {
                counts.remove(&self.key);
            }
        }
    }
}

#[derive(Clone)]
struct Route {
    bindings: Arc<RouteBindings>,
    channel: u16,
    epoch: u32,
    sequence: u64,
    operation: Operation,
}

impl Route {
    fn when_current<T>(&self, f: impl FnOnce() -> T) -> Option<T> {
        // Removing the binding and enqueuing a frame must use the same lock.
        let routes = self.bindings.inner.read().ok()?;
        let facts = routes.get(&(self.channel, self.epoch))?;
        if self.bindings.bind_sequence(self.channel, self.epoch) != Some(self.sequence)
            || !self.operation.admits(facts)
        {
            return None;
        }
        Some(f())
    }
}

#[derive(serde::Deserialize)]
struct Method {
    method: String,
}

pub(super) fn identify(frame: &Frame, facts: &AcceptedBindFacts) -> Option<Operation> {
    if facts.surface != RouteSurface::Management {
        return None;
    }
    Operation::named(&serde_json::from_slice::<Method>(&frame.body).ok()?.method)
}

/// Route these services before the ordinary single-reply handler. A watch
/// owns its stream, and a batch must check authority at the actual writer.
pub(crate) fn dispatch(
    frame: &Frame,
    writer: &mpsc::Sender<Frame>,
    planes: &Planes,
    arrived: Instant,
) -> bool {
    let header = &frame.header;
    let Some(facts) = planes.routes.get(header.channel, header.epoch) else {
        return false;
    };
    let Some(operation) = identify(frame, &facts) else {
        return false;
    };
    let Some(sequence) = planes.routes.bind_sequence(header.channel, header.epoch) else {
        return true;
    };
    let cancellation = planes
        .cancellations
        .register((header.channel, header.epoch, header.corr));
    let frame = frame.clone();
    let writer = writer.clone();
    let planes = planes.clone();
    tokio::spawn(async move {
        let guard = planes.health.enter_request();
        let _ = serve(
            &frame,
            &writer,
            &facts,
            &planes,
            operation,
            (arrived, sequence, cancellation.handle()),
            guard,
        )
        .await;
    });
    true
}

enum Request<'a> {
    Addresses,
    State(StateRequest<'a>),
    Watch,
    Gap(GapRequest<'a>),
    Batch(Notice<'a>),
}

impl<'a> Request<'a> {
    fn parse(operation: Operation, request: &'a Value) -> Option<Self> {
        if request.as_object()?.len() != 2 {
            return None;
        }
        let params = request.get("params")?;
        Some(match operation {
            Operation::Addresses if params.as_object()?.is_empty() => Self::Addresses,
            Operation::Watch if params.as_object()?.is_empty() => Self::Watch,
            Operation::State => Self::State(StateRequest::parse(params)?),
            Operation::Gap => Self::Gap(GapRequest::parse(params)?),
            Operation::Batch => Self::Batch(Notice::parse(params)?),
            _ => return None,
        })
    }
}

async fn serve(
    frame: &Frame,
    writer: &mpsc::Sender<Frame>,
    facts: &AcceptedBindFacts,
    planes: &Planes,
    operation: Operation,
    (arrived, sequence, cancel): (Instant, u64, &CancelHandle),
    guard: InFlightGuard,
) -> Result<(), ModuleError> {
    // Neither decoding arguments nor looking up the source can distinguish an
    // uninvited caller's guessed assignment from a nonexistent one.
    if !operation.admits(facts) {
        return reply(
            frame,
            writer,
            service::error(
                "principal_denied",
                "This caller cannot use this Mail operation.",
            ),
        )
        .await;
    }
    let json = cerebellum_ability::package::parse_json_with_unique_members(&frame.body)
        .unwrap_or_default();
    let Some(request) = Request::parse(operation, &json) else {
        return reply(
            frame,
            writer,
            service::error("invalid_request", "Check the mail source request."),
        )
        .await;
    };
    let connection = &planes.mail_source;
    let source = connection.source.lock().unwrap().clone();
    let Some(source) = source else {
        let body = if operation == Operation::Batch {
            service::avoided()
        } else {
            service::source_unavailable(State::Unknown)
        };
        return reply(frame, writer, body).await;
    };
    let channel = frame.header.channel;
    let epoch = frame.header.epoch;
    let route = Route {
        bindings: Arc::clone(&planes.routes),
        channel,
        epoch,
        sequence,
        operation,
    };
    let end = arrived
        + Duration::from_millis(match operation {
            Operation::Addresses | Operation::State | Operation::Gap | Operation::Watch => PAGE_MS,
            Operation::Batch => BATCH_MS,
        });
    if let Request::Watch = request {
        return watch(
            frame,
            writer,
            connection,
            &source,
            route,
            cancel,
            (end, guard),
        )
        .await;
    }

    let permit_open = {
        let route = route.clone();
        let source = Arc::downgrade(&source);
        let draining = Arc::clone(&planes.draining);
        let cancel = cancel.clone();
        Arc::new(move || {
            Instant::now() < end
                && !cancel.is_cancelled()
                && !draining.load(std::sync::atomic::Ordering::Acquire)
                && source.upgrade().is_some_and(|source| source.open())
                && route.when_current(|| ()).is_some()
        })
    };
    enum Answer {
        Plain(Vec<u8>),
        Checked(Box<NoticeResponse>),
    }
    let unavailable = || {
        if operation == Operation::Batch {
            service::avoided()
        } else {
            service::source_unavailable(State::Unknown)
        }
    };
    let run = async {
        if !permit_open() {
            return Answer::Plain(unavailable());
        }
        Answer::Plain(match request {
            Request::Addresses => source.addresses(end).await,
            Request::State(args) => source.state(args).await,
            Request::Gap(args) => source.gap_seen(args, end, permit_open.clone()).await,
            Request::Batch(notice) => {
                return Answer::Checked(Box::new(
                    Box::pin(source.next_batch(notice, end, permit_open.clone())).await,
                ))
            }
            Request::Watch => unreachable!("watch routed separately"),
        })
    };
    let answer = tokio::select! {
        biased;
        _ = connection.closed() => return Ok(()),
        _ = planes.routes.closed(channel, epoch) => return Ok(()),
        _ = writer.closed() => return Ok(()),
        _ = cancel.cancelled() => Answer::Plain(unavailable()),
        result = tokio::time::timeout_at(end, run) => result.unwrap_or_else(|_| Answer::Plain(unavailable())),
    };

    let permit = tokio::select! {
        biased;
        _ = connection.closed() => return Ok(()),
        _ = planes.routes.closed(channel, epoch) => return Ok(()),
        ready = tokio::time::timeout_at(end, writer.reserve()) => match ready {
            Ok(Ok(permit)) => permit,
            _ => return Ok(()),
        },
    };
    #[cfg(any(test, module_fixtures))]
    connection.before_queue.arrive().await;
    let mut permit = Some(permit);
    let cancelled = unavailable();
    let mut enqueue = |body: &[u8]| {
        let Ok(live) = connection.source.try_lock() else {
            return Queue::Busy;
        };
        if !live.as_ref().is_some_and(|live| Arc::ptr_eq(live, &source)) {
            return Queue::SentOrClosed;
        }
        match route
            .bindings
            .try_at_bind((channel, epoch), sequence, |facts| {
                if operation.admits(facts) {
                    let stopped = Instant::now() >= end
                        || cancel.is_cancelled()
                        || !source.open()
                        || planes.draining.load(std::sync::atomic::Ordering::Acquire);
                    let body = if stopped { cancelled.as_slice() } else { body };
                    if let Some(permit) = permit.take() {
                        permit.send(mail_frame(frame, FrameType::Response, body.to_vec()));
                    }
                }
            }) {
            Err(()) => Queue::Busy,
            Ok(_) => Queue::SentOrClosed,
        }
    };
    match answer {
        Answer::Plain(body) => {
            while matches!(enqueue(&body), Queue::Busy) && Instant::now() < end {
                tokio::task::yield_now().await;
            }
        }
        Answer::Checked(response) => response.enqueue(&source, end, enqueue).await,
    }
    Ok(())
}

fn mail_frame(request: &Frame, ty: FrameType, body: Vec<u8>) -> Frame {
    let h = &request.header;
    Frame::build_with_version(
        h.ver,
        ty,
        crate::control_flags(),
        h.channel,
        h.epoch,
        h.corr,
        body,
    )
    .unwrap_or_else(|_| {
        Frame::build_with_version(
            h.ver,
            FrameType::Response,
            crate::control_flags(),
            h.channel,
            h.epoch,
            h.corr,
            service::source_unavailable(State::Unknown),
        )
        .expect("the fixed refusal fits in a frame")
    })
}

async fn reply(
    request: &Frame,
    writer: &mpsc::Sender<Frame>,
    body: Vec<u8>,
) -> Result<(), ModuleError> {
    tokio::time::timeout(
        Duration::from_secs(10),
        crate::send(writer, mail_frame(request, FrameType::Response, body)),
    )
    .await
    .unwrap_or(Ok(()))
}

async fn watch(
    frame: &Frame,
    writer: &mpsc::Sender<Frame>,
    connection: &Connection,
    source: &Service,
    route: Route,
    cancel: &CancelHandle,
    (first_end, guard): (Instant, InFlightGuard),
) -> Result<(), ModuleError> {
    let Some(_slot) = connection.watch((route.channel, route.epoch, route.sequence)) else {
        return reply(
            frame,
            writer,
            service::error("busy", "Too many Mail watches are open on this route."),
        )
        .await;
    };
    let mut guard = Some(guard);
    let mut changes = source.watch();
    let mut last = None;
    let closed = route.bindings.closed(route.channel, route.epoch);
    tokio::pin!(closed);
    loop {
        let next = async {
            if last.is_none() {
                tokio::time::timeout_at(first_end, writer.reserve())
                    .await
                    .ok()?
                    .ok()
            } else {
                changes.changed().await?;
                writer.reserve().await.ok()
            }
        };
        let permit = tokio::select! {
            biased;
            _ = connection.closed() => return Ok(()),
            _ = &mut closed => return Ok(()),
            _ = cancel.cancelled() => break,
            _ = writer.closed() => return Ok(()),
            permit = next => match permit {
                Some(permit) => permit,
                None => break,
            },
        };
        // Do not queue snapshots behind a stalled writer. By the time the
        // writer can accept another frame, only the newest counter matters.
        let digest = changes.counter();
        if last == Some(digest) {
            continue;
        }
        // In the same envelope as an answer: Alfonso drops an event without it, and
        // a row on its page would then keep the state from before the change.
        let body = format!("{{\"result\":{{\"digest\":\"{digest}\"}}}}").into_bytes();
        let live = connection.source.lock().unwrap();
        if live.is_none()
            || route
                .when_current(|| permit.send(mail_frame(frame, FrameType::StreamData, body)))
                .is_none()
        {
            return Ok(());
        }
        // A live watch spends most of its time waiting for changes. Only
        // getting its first frame into the writer counts as a request.
        drop(guard.take());
        last = Some(digest);
    }
    // On unbind the daemon has already ended the caller's stream. When the
    // route survives a cancellation, its peer can receive the normal terminal.
    let permit = tokio::select! {
        biased;
        _ = connection.closed() => return Ok(()),
        _ = &mut closed => return Ok(()),
        ready = tokio::time::timeout(Duration::from_secs(1), writer.reserve()) => match ready {
            Ok(Ok(permit)) => permit,
            _ => return Ok(()),
        },
    };
    let live = connection.source.lock().unwrap();
    if live.is_some() {
        route.when_current(|| permit.send(mail_frame(frame, FrameType::StreamEnd, Vec::new())));
    }
    Ok(())
}
