use std::{
    io,
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

use cerebellum_macos::apple_mail::MailProcess;
use serde_json::Value;
use subc_protocol::MachineId;

use crate::mail_address::{
    apple::{AppleMail, Native},
    assigned::accounts::Loopback,
    progress_directory::Directory,
    MailWorker,
};

pub(crate) async fn attended_worker(
    process: MailProcess,
    machine: &MachineId,
) -> Option<(Arc<MailWorker>, Value)> {
    let source =
        AppleMail::new(Arc::new(Native::attended()), Arc::default()).for_attended_pair(process);
    let mail = Arc::new(MailWorker::start(source).ok()?);
    // The registry needs a real picker ID to assign an account. The same
    // worker must prove the whole fixture before any of the routes can read.
    let inventory = mail
        .assigned_picker(Loopback::Refuse, Instant::now() + Duration::from_secs(10))
        .await
        .ok()?
        .ok()?;
    let picker = serde_json::to_value(inventory.picker(machine)?).ok()?;
    Some((mail, picker))
}

pub(crate) struct PositionFile(Directory);

impl PositionFile {
    const FILE: &str = "desk-positions.json";

    pub(crate) fn open(home: &Path) -> Option<Self> {
        Some(Self(Directory::open(home).ok()??))
    }

    pub(crate) fn read(&self) -> io::Result<Option<Vec<u8>>> {
        self.0.read(Self::FILE, 2_048)
    }

    pub(crate) fn replace(&self, bytes: &[u8]) -> io::Result<()> {
        self.0.replace(Self::FILE, bytes)
    }
}
