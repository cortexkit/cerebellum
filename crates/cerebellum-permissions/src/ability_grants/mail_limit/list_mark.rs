//! A complete current list counts only for this computer's membership in its Connected Devices group.

use std::{fs, io, io::Read as _, path::PathBuf};

use cerebellum_core::{file_replace::write_atomically, private_fs::permission_file};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use crate::fleet_permissions::{Fleet, MailMembership};

use super::{replies::Inventory, AbilityGrants, Applied, WatchStamp};
use std::sync::Arc;

#[derive(Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct Mark {
    version: u32,
    machine: String,
    group: String,
    membership: String,
}

impl AbilityGrants {
    pub fn remember_mail_list(
        &self,
        inventory: &Arc<Inventory>,
        stamp: WatchStamp,
        mark: &MailListMark,
        began: &MailMembership,
    ) -> io::Result<()> {
        if self.lock().is_ok_and(|state| {
            let mail = &state.mail;
            !inventory.offline()
                && inventory.of_group(began)
                && mail.service_identified
                && mail.watch_current()
                && mail.seen_watch == stamp
                && mail
                    .inventory
                    .as_ref()
                    .is_some_and(|latest| Arc::ptr_eq(latest, inventory))
                && mail.disk.proof("").is_some()
                && !mail.write_pending()
                && inventory.rows.iter().all(|row| {
                    !row.restricted
                        || mail.disk.durable(
                            &row.agent_id,
                            Applied {
                                revision: row.restriction_revision,
                                restricted: true,
                            },
                        )
                })
        }) {
            mark.write(began)?;
        }
        Ok(())
    }
}

impl From<&MailMembership> for Mark {
    fn from(member: &MailMembership) -> Self {
        Self {
            version: 1,
            machine: member.machine.clone(),
            group: member.group.clone(),
            membership: member.membership.clone(),
        }
    }
}

pub struct MailListMark {
    directory: PathBuf,
    members: watch::Receiver<Option<MailMembership>>,
}

impl MailListMark {
    pub const FILE: &str = "mail-list-read.json";

    pub fn new(directory: PathBuf, fleet: &Fleet) -> Self {
        Self {
            directory,
            members: fleet.mail_membership(),
        }
    }

    pub fn members(&self) -> watch::Receiver<Option<MailMembership>> {
        self.members.clone()
    }

    fn read(&self) -> Option<Mark> {
        let path = self.directory.join(Self::FILE);
        if !fs::symlink_metadata(&path).ok()?.is_file() {
            return None;
        }
        let file = permission_file::open(&self.directory, &path).ok()?;
        let mut bytes = Vec::new();
        file.take(4097).read_to_end(&mut bytes).ok()?;
        (bytes.len() <= 4096).then_some(())?;
        serde_json::from_slice(&bytes).ok()
    }

    pub fn matches(&self, member: &MailMembership) -> bool {
        self.read().as_ref() == Some(&Mark::from(member))
    }

    pub(super) fn write(&self, began: &MailMembership) -> io::Result<()> {
        let current = self.members.borrow();
        if current.as_ref() == Some(began) && !self.matches(began) {
            let bytes = serde_json::to_vec(&Mark::from(began))?;
            write_atomically(&self.directory.join(Self::FILE), &bytes)?;
        }
        Ok(())
    }
}
