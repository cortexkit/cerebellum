//! Timed desk-probe observations, buffered instead of written on the I/O path.

use std::collections::VecDeque;
use std::fmt::{self, Debug};
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const MAX_EVENTS: usize = 16_384;

#[derive(Clone)]
pub struct Trace(Arc<Mutex<Buffer>>, Instant);

impl Default for Trace {
    fn default() -> Self {
        Self(Arc::default(), Instant::now())
    }
}

#[derive(Default)]
struct Buffer {
    events: VecDeque<Event>,
    omitted: usize,
}

#[derive(Clone)]
struct Context {
    trace: Trace,
    label: &'static str,
}

tokio::task_local! {
    static CONTEXT: Context;
}

impl Trace {
    pub async fn scope<T>(&self, label: &'static str, work: impl Future<Output = T>) -> T {
        CONTEXT
            .scope(
                Context {
                    trace: self.clone(),
                    label,
                },
                work,
            )
            .await
    }

    pub fn drain(&self) -> (usize, VecDeque<Event>) {
        let mut buffer = self.0.lock().unwrap();
        (
            std::mem::take(&mut buffer.omitted),
            std::mem::take(&mut buffer.events),
        )
    }
}

/// Label events from a served `computer.*` call separately from the probe's own observations.
pub async fn section<T>(label: &'static str, work: impl Future<Output = T>) -> T {
    if let Ok(trace) = CONTEXT.try_with(|context| context.trace.clone()) {
        trace.scope(label, work).await
    } else {
        work.await
    }
}

/// `spawn_blocking` does not inherit task-local values.
pub fn carry<T>(work: impl FnOnce() -> T) -> impl FnOnce() -> T {
    let context = CONTEXT.try_with(Clone::clone).ok();
    move || match context {
        Some(context) => CONTEXT.sync_scope(context, work),
        None => work(),
    }
}

pub struct Event {
    label: &'static str,
    function: &'static str,
    request: &'static str,
    elapsed: Duration,
    failure: Option<String>,
    detail: Option<String>,
}

impl Event {
    pub fn request(&self) -> &'static str {
        self.request
    }

    pub fn elapsed(&self) -> Duration {
        self.elapsed
    }

    pub fn detail(&self) -> Option<&str> {
        self.detail.as_deref()
    }
}

impl fmt::Display for Event {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            out,
            "trace {}: {} [{}] {:?}: {}",
            self.label,
            self.function,
            self.request,
            self.elapsed,
            self.failure
                .as_deref()
                .or(self.detail.as_deref())
                .unwrap_or("ok")
        )
    }
}

pub struct Step(Option<(Context, &'static str, &'static str, Instant)>);

impl Step {
    pub fn start(function: &'static str, request: &'static str) -> Self {
        Self(
            CONTEXT
                .try_with(|context| (context.clone(), function, request, Instant::now()))
                .ok(),
        )
    }

    pub fn at(function: &'static str, request: &'static str, started: Instant) -> Self {
        Self(
            CONTEXT
                .try_with(|context| (context.clone(), function, request, started))
                .ok(),
        )
    }

    // Never log a successful reply: it may contain a window title, keymap or text.
    pub fn result<T, E: Debug>(mut self, result: Result<T, E>) -> Result<T, E> {
        self.finish(|| result.as_ref().err().map(|error| format!("{error:?}")));
        result
    }

    pub fn run<T, E: Debug>(self, read: impl FnOnce() -> Result<T, E>) -> Result<T, E> {
        self.result(read())
    }

    fn finish(&mut self, failure: impl FnOnce() -> Option<String>) {
        let Some((context, function, request, start)) = self.0.take() else {
            return;
        };
        let event = Event {
            label: context.label,
            function,
            request,
            elapsed: start.elapsed(),
            failure: failure(),
            detail: None,
        };
        append(&context, event);
    }
}

fn append(context: &Context, event: Event) {
    let mut buffer = context.trace.0.lock().unwrap();
    if buffer.events.len() == MAX_EVENTS {
        buffer.events.pop_front();
        buffer.omitted += 1;
    }
    buffer.events.push_back(event);
}

impl Drop for Step {
    fn drop(&mut self) {
        self.finish(|| Some("interrupted before returning a result".into()));
    }
}

#[derive(Clone, Copy)]
struct Deadlines {
    origin: Instant,
    input: Instant,
    restore_request: Instant,
}

tokio::task_local! {
    static DEADLINES: Deadlines;
}

/// A timing window captured before activation, also usable on the restore worker.
#[derive(Clone)]
pub struct Timeline {
    context: Context,
    deadlines: Deadlines,
}

impl Timeline {
    pub fn capture(origin: Instant, input: Instant, restore_request: Instant) -> Option<Self> {
        let context = CONTEXT.try_with(Clone::clone).ok()?;
        Some(Self {
            context,
            deadlines: Deadlines {
                origin,
                input,
                restore_request,
            },
        })
    }

    pub fn with_phases<T>(&self, work: impl FnOnce() -> T) -> T {
        DEADLINES.sync_scope(self.deadlines, work)
    }

    pub fn phase(&self, function: &'static str, request: &'static str) -> Phase {
        Phase(Some((
            self.context.clone(),
            Some(self.deadlines),
            function,
            request,
            Instant::now(),
        )))
    }
}

pub fn phase(function: &'static str, request: &'static str) -> Phase {
    let deadlines = DEADLINES.try_with(|window| *window).ok();
    Phase(
        CONTEXT
            .try_with(|context| {
                (
                    context.clone(),
                    deadlines,
                    function,
                    request,
                    Instant::now(),
                )
            })
            .ok(),
    )
}

pub fn is_recording() -> bool {
    CONTEXT.try_with(|_| ()).is_ok()
}

/// A point on the trace's shared monotonic clock, even without a fronting deadline.
pub fn point_at(function: &'static str, request: &'static str, at: Instant) {
    let _ = CONTEXT.try_with(|context| {
        note(
            function,
            request,
            format_args!(
                "trace_time=+{:?}",
                at.saturating_duration_since(context.trace.1)
            ),
        );
    });
}

pub fn note(function: &'static str, request: &'static str, detail: fmt::Arguments<'_>) {
    let _ = CONTEXT.try_with(|context| {
        append(
            context,
            Event {
                label: context.label,
                function,
                request,
                elapsed: Duration::ZERO,
                failure: None,
                detail: Some(detail.to_string()),
            },
        )
    });
}

type PhaseStart = (
    Context,
    Option<Deadlines>,
    &'static str,
    &'static str,
    Instant,
);

/// Logs timing, not a result or any request contents, even on an early return.
pub struct Phase(Option<PhaseStart>);

impl Drop for Phase {
    fn drop(&mut self) {
        let Some((context, deadlines, function, request, start)) = self.0.take() else {
            return;
        };
        let end = Instant::now();
        let detail = deadlines.map(|d| {
            format!(
                "at +{:?}..+{:?}; input_cutoff={}; restore_request_deadline={}",
                start.saturating_duration_since(d.origin),
                end.saturating_duration_since(d.origin),
                relative_to_cutoff(start, end, d.input),
                relative_to_cutoff(start, end, d.restore_request),
            )
        });
        append(
            &context,
            Event {
                label: context.label,
                function,
                request,
                elapsed: end.duration_since(start),
                failure: None,
                detail: detail.or_else(|| Some("timed".into())),
            },
        );
    }
}

fn relative_to_cutoff(start: Instant, end: Instant, cutoff: Instant) -> &'static str {
    if start >= cutoff {
        "already_elapsed"
    } else if end >= cutoff {
        "crossed_here"
    } else {
        "within"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cutoff_crossing_is_attributed_to_the_phase_that_spans_it() {
        let start = Instant::now();
        let cutoff = start + Duration::from_millis(5);
        let after = cutoff + Duration::from_millis(1);
        assert_eq!(relative_to_cutoff(start, start, cutoff), "within");
        assert_eq!(relative_to_cutoff(start, cutoff, cutoff), "crossed_here");
        assert_eq!(relative_to_cutoff(cutoff, after, cutoff), "already_elapsed");
    }

    #[tokio::test]
    async fn trace_separates_plane_workers_from_observation_and_omits_reply_data() {
        let trace = Trace::default();
        trace
            .scope("example", async {
                let _ = Step::start("keyboard_map_for", "XkbGetMap")
                    .result(Ok::<_, ()>("successful reply body"));
                section("computer.open_app", async {
                    tokio::task::spawn_blocking(carry(|| {
                        let _ =
                            Step::start("client_stack", "GetProperty _NET_CLIENT_LIST_STACKING")
                                .result(Err::<(), _>("Connection"));
                    }))
                    .await
                    .unwrap();
                    drop(Step::start("LinuxSession::discover", "wait for X11 worker"));
                })
                .await;
            })
            .await;
        let (omitted, events) = trace.drain();
        assert_eq!(omitted, 0);
        assert_eq!(events.len(), 3);
        assert_eq!(events[0].label, "example");
        assert!(!events[0].to_string().contains("successful reply body"));
        assert_eq!(events[1].label, "computer.open_app");
        assert_eq!(events[1].function, "client_stack");
        assert_eq!(events[1].request, "GetProperty _NET_CLIENT_LIST_STACKING");
        assert_eq!(events[1].failure.as_deref(), Some("\"Connection\""));
        assert_eq!(
            events[2].failure.as_deref(),
            Some("interrupted before returning a result")
        );
        assert!(trace.drain().1.is_empty());
    }
}
