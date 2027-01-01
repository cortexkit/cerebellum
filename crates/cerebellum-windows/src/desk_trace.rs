//! Buffered observations for the approved desk probe, including workers that
//! are still in a Windows call when the caller's deadline expires.

use std::collections::{BTreeMap, VecDeque};
use std::fmt::{self, Debug};
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const MAX_EVENTS: usize = 16_384;

#[derive(Clone, Default)]
pub struct Trace(
    Arc<Mutex<Buffer>>,
    #[cfg(any(test, feature = "spawn-test-fixtures"))] Option<&'static str>,
);

#[derive(Default)]
struct Buffer {
    next: u64,
    next_scope: u64,
    pending: BTreeMap<u64, Started>,
    events: VecDeque<Event>,
    omitted: usize,
}

#[derive(Clone)]
pub struct Context {
    trace: Trace,
    label: &'static str,
    scope: u64,
}

tokio::task_local! {
    static CONTEXT: Context;
}

impl Trace {
    #[cfg(any(test, feature = "spawn-test-fixtures"))]
    #[doc(hidden)]
    pub fn panic_on_successful_step_for_test(mut self, step: &'static str) -> Self {
        self.1 = Some(step);
        self
    }

    pub async fn scope<T>(&self, label: &'static str, work: impl Future<Output = T>) -> T {
        CONTEXT.scope(self.context(label), work).await
    }

    pub fn observe<T>(&self, label: &'static str, work: impl FnOnce() -> T) -> T {
        self.context(label).run(work)
    }

    fn context(&self, label: &'static str) -> Context {
        let mut buffer = self.0.lock().unwrap();
        let scope = buffer.next_scope;
        buffer.next_scope += 1;
        Context {
            trace: self.clone(),
            label,
            scope,
        }
    }

    /// Drain completed steps and snapshot any native calls still in flight.
    pub fn drain(&self) -> (usize, VecDeque<Event>) {
        let mut buffer = self.0.lock().unwrap();
        let mut events = std::mem::take(&mut buffer.events);
        events.extend(
            buffer
                .pending
                .values()
                .map(|start| start.event("in flight".into())),
        );
        (std::mem::take(&mut buffer.omitted), events)
    }
}

impl Context {
    pub fn capture() -> Option<Self> {
        CONTEXT.try_with(Clone::clone).ok()
    }

    pub fn run<T>(self, work: impl FnOnce() -> T) -> T {
        CONTEXT.sync_scope(self, work)
    }
}

/// A blocking thread does not inherit the async caller's trace.
pub fn carry<T>(work: impl FnOnce() -> T) -> impl FnOnce() -> T {
    let context = Context::capture();
    move || match context {
        Some(context) => context.run(work),
        None => work(),
    }
}

struct Started {
    label: &'static str,
    scope: u64,
    step: &'static str,
    time: Instant,
}

impl Started {
    fn event(&self, detail: String) -> Event {
        Event {
            label: self.label,
            scope: self.scope,
            step: self.step,
            elapsed: self.time.elapsed(),
            detail,
        }
    }
}

pub struct Event {
    label: &'static str,
    scope: u64,
    step: &'static str,
    elapsed: Duration,
    detail: String,
}

impl Event {
    pub fn step(&self) -> &'static str {
        self.step
    }

    /// The failure detail or note; a successful step reads "ok".
    pub fn detail(&self) -> &str {
        &self.detail
    }
}

impl fmt::Display for Event {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            out,
            "trace {}#{}: {} {:?}: {}",
            self.label, self.scope, self.step, self.elapsed, self.detail
        )
    }
}

pub struct Step(Option<(Trace, u64)>);

impl Step {
    pub fn start(step: &'static str) -> Self {
        Self(
            CONTEXT
                .try_with(|context| {
                    let mut buffer = context.trace.0.lock().unwrap();
                    let id = buffer.next;
                    buffer.next += 1;
                    buffer.pending.insert(
                        id,
                        Started {
                            label: context.label,
                            scope: context.scope,
                            step,
                            time: Instant::now(),
                        },
                    );
                    (context.trace.clone(), id)
                })
                .ok(),
        )
    }

    /// Do not log a successful reply: it can contain paths, window text or tokens.
    pub fn result<T, E: Debug>(mut self, result: Result<T, E>) -> Result<T, E> {
        self.finish(result.is_ok(), || match &result {
            Ok(_) => "ok".into(),
            Err(error) => format!("{error:?}"),
        });
        result
    }

    pub fn detail(mut self, detail: fmt::Arguments<'_>) {
        self.finish(false, || detail.to_string());
    }

    fn finish(&mut self, successful_result: bool, detail: impl FnOnce() -> String) {
        let Some((trace, id)) = self.0.take() else {
            return;
        };
        let mut buffer = trace.0.lock().unwrap();
        let start = buffer.pending.remove(&id).unwrap();
        #[cfg(not(any(test, feature = "spawn-test-fixtures")))]
        let _ = successful_result;
        #[cfg(any(test, feature = "spawn-test-fixtures"))]
        if successful_result && trace.1 == Some(start.step) {
            // Panic at completion without poisoning the trace during unwind.
            drop(buffer);
            panic!("injected successful trace completion: {}", start.step);
        }
        if buffer.events.len() == MAX_EVENTS {
            buffer.events.pop_front();
            buffer.omitted += 1;
        }
        buffer.events.push_back(start.event(detail()));
    }
}

impl Drop for Step {
    fn drop(&mut self) {
        self.finish(false, || "interrupted before returning a result".into());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desk_trace_reports_in_flight_steps_and_carries_only_failure_detail() {
        let trace = Trace::default();
        let work = trace.observe("caller", || {
            carry(|| {
                let step = Step::start("WinVerifyTrust");
                assert_eq!(trace.drain().1[0].detail, "in flight");
                step.result(Err::<(), _>(123)).unwrap_err();
                Step::start("read")
                    .result(Ok::<_, ()>("successful data is private"))
                    .unwrap();
            })
        });
        std::thread::scope(|scope| scope.spawn(work).join().unwrap());
        let (omitted, events) = trace.drain();
        assert_eq!(omitted, 0);
        assert_eq!(events[0].label, "caller");
        assert_eq!(events[0].detail, "123");
        assert_eq!(events[1].detail, "ok");
        assert!(trace.drain().1.is_empty());
    }
}
