use super::*;

pub trait QuarantineFixture {
    fn enter(
        &self,
        bundle_identity: Option<String>,
        action: &'static str,
        terminal: Option<Arc<dyn DesktopCall>>,
    ) -> Arc<WorkerLease>;
    fn busy(
        &self,
        own: Option<&WorkerLease>,
        pid: Option<u32>,
        bundle_identity: Option<&str>,
    ) -> Option<&'static str>;
    fn is_empty(&self) -> bool;
}

impl QuarantineFixture for Arc<ExecutionQuarantine> {
    fn enter(
        &self,
        bundle_identity: Option<String>,
        action: &'static str,
        terminal: Option<Arc<dyn DesktopCall>>,
    ) -> Arc<WorkerLease> {
        ExecutionQuarantine::enter(self, bundle_identity, action, terminal)
    }
    fn busy(
        &self,
        own: Option<&WorkerLease>,
        pid: Option<u32>,
        bundle_identity: Option<&str>,
    ) -> Option<&'static str> {
        self.as_ref().busy(own, pid, bundle_identity)
    }
    fn is_empty(&self) -> bool {
        self.as_ref().is_empty()
    }
}

pub trait WorkerFixture {
    fn bind(&self, grant: &ProcessGrant);
}

impl WorkerFixture for WorkerLease {
    fn bind(&self, grant: &ProcessGrant) {
        self.bind(grant);
    }
}

pub trait CallWorkFixture {
    fn bind(
        &self,
        quarantine: &ExecutionQuarantine,
        grant: &ProcessGrant,
    ) -> impl Future<Output = Option<Value>>;
    fn new(
        terminal: Option<Arc<dyn DesktopCall>>,
        budget: Duration,
        lease: Option<Arc<WorkerLease>>,
        permits: Option<Arc<CallPermits>>,
    ) -> Self;
    fn current() -> Self;
    fn scope<T>(self, future: impl Future<Output = T>) -> impl Future<Output = T>;
    fn deadline(&self) -> Instant;
    fn dispatch_deadline(&self) -> Instant;
    fn with_screen(self, screen: ScreenWatch) -> Self;
    fn with_cancel(self, cancel: CancelHandle) -> Self;
    fn publish_posting(&self, ledger: &Arc<OwnInputLedger>, posting: &Posting);
}

use std::future::Future;

impl CallWorkFixture for CallWork {
    fn bind(
        &self,
        quarantine: &ExecutionQuarantine,
        grant: &ProcessGrant,
    ) -> impl Future<Output = Option<Value>> {
        self.bind(quarantine, grant)
    }
    fn new(
        terminal: Option<Arc<dyn DesktopCall>>,
        budget: Duration,
        lease: Option<Arc<WorkerLease>>,
        permits: Option<Arc<CallPermits>>,
    ) -> Self {
        Self::new(terminal, budget, lease, permits)
    }
    fn current() -> Self {
        Self::current()
    }
    fn scope<T>(self, future: impl Future<Output = T>) -> impl Future<Output = T> {
        self.scope(future)
    }
    fn deadline(&self) -> Instant {
        self.deadline()
    }
    fn dispatch_deadline(&self) -> Instant {
        self.dispatch_deadline()
    }
    fn with_screen(self, screen: ScreenWatch) -> Self {
        self.with_screen(screen)
    }
    fn with_cancel(self, cancel: CancelHandle) -> Self {
        self.with_cancel(cancel)
    }
    fn publish_posting(&self, ledger: &Arc<OwnInputLedger>, posting: &Posting) {
        self.publish_posting(ledger, posting);
    }
}
