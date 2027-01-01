use crate::{AcceptedBindFacts, Planes};
use cerebellum_ability_service::mail_address::{
    source::{
        service::{Service, TestPause},
        tool::Config,
    },
    MailWorker,
};
use std::{path::PathBuf, sync::Arc};
use subc_protocol::scope::ScopeStamp;

use crate::private_content::PrivateContent;

pub use crate::management_dispatch::mail_source::{ADDRESSES, BATCH, GAP, STATE, WATCH};
pub use crate::test_support::mail_source_vectors::Samples;
pub use crate::tool_provider::assigned_mail_definition;

/// A separate private-content store for a fixture's marks and failure injection.
pub struct Marks(PrivateContent);

impl Marks {
    pub fn in_memory() -> Self {
        Self(PrivateContent::in_memory())
    }

    pub fn at(path: PathBuf) -> Self {
        Self(PrivateContent::open(path))
    }
}

pub fn install_readers(planes: &mut Planes, worker: MailWorker, config: Config, marks: Marks) {
    planes.mail_address = Some(Arc::new(worker));
    planes.assigned_mail = Some(config);
    planes.private_content = Arc::new(marks.0);
    planes.activity = cerebellum_core::activity::ActivityLog::in_memory();
}

pub fn set_records(planes: &mut Planes, records: crate::journal::call_records::CallRecords) {
    planes.calls = Arc::new(records);
}

pub fn install_service(planes: &Planes, service: Service) {
    planes.mail_source.install(service);
}

pub fn close_service(planes: &Planes) {
    planes.mail_source.close();
}

pub fn picker_waiters(planes: &Planes) -> usize {
    planes.mail_source.picker_waiters()
}

pub fn before_queue(planes: &Planes) -> &TestPause {
    &planes.mail_source.before_queue
}

pub fn active_head(planes: &Planes, stamp: &ScopeStamp) -> AcceptedBindFacts {
    planes.routes.run_head(stamp).unwrap()
}

pub fn set_stored_barrier(planes: &Planes, barrier: crate::egress::StoredTestBarrier) {
    *planes.egress_deadlines.stored_test_barrier.lock().unwrap() = Some(barrier);
}

pub fn activity(planes: &Planes) -> &cerebellum_core::activity::ActivityLog {
    &planes.activity
}
