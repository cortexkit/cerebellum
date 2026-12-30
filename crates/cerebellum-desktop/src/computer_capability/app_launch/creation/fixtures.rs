use super::*;

pub fn use_creation_clock(
    attempt: &mut DaemonCreation,
    read: Box<dyn Fn() -> Instant + Send + Sync>,
) {
    attempt.clock = Some(read);
}

pub fn creation_deadline(attempt: &DaemonCreation) -> Instant {
    attempt.deadline
}

pub fn before_daemon_creation_admission(
    attempt: &mut DaemonCreation,
    checkpoint: Box<dyn Fn() + Send + Sync>,
) {
    attempt.before_final_admission = Some(checkpoint);
}

/// The call that asked for this creation, and its permit.
pub fn creation_call(attempt: &DaemonCreation) -> &(Arc<dyn DesktopCall>, LaunchPermit) {
    attempt.terminal.as_ref().unwrap()
}

pub trait CreationWaiterFixture {
    fn started(&self) -> bool;
    fn stopped(&self) -> bool;
    fn creation_committed(&self) -> bool;
}

impl CreationWaiterFixture for CreationWaiter {
    fn started(&self) -> bool {
        self.latch.started()
    }
    fn stopped(&self) -> bool {
        self.latch.stopped()
    }
    fn creation_committed(&self) -> bool {
        self.latch.creation_committed()
    }
}
