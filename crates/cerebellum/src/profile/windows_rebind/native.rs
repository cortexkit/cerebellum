use super::{account_directories, is_private_staging_name, DirectoryRefusal, EntryKind};
use crate::profile::{
    rebind_registry_error, rebind_root_refusal, record_integrity, require_windows_root_path,
    windows_fs, DocumentRootIdentity, DurableRebindElicitation, ProfileRegistry, RebindProvenance,
    RebindRefusal, RebindReport, RegistryDocument, RootError, WindowsDirectoryPin,
    PROFILE_ROOT_REBINDS_FILE, PROFILE_ROOT_REBIND_RECORD_SCHEMA, REGISTRY_FILE,
};
use serde::{Deserialize, Serialize};
use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, Write};
use std::ops::Deref;
use std::path::{Component, Path};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WindowsRebindReport {
    root: RebindReport<WindowsDirectoryPin, WindowsDirectoryPin>,
    profiles: Vec<ProfileRepin>,
}

impl Deref for WindowsRebindReport {
    type Target = RebindReport<WindowsDirectoryPin, WindowsDirectoryPin>;

    fn deref(&self) -> &Self::Target {
        &self.root
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProfileRepin {
    record_id: String,
    old_pin: WindowsDirectoryPin,
    new_pin: WindowsDirectoryPin,
}

#[derive(Serialize)]
struct WindowsRebindRecord<'a> {
    schema: &'static str,
    old_identity: &'a WindowsDirectoryPin,
    new_identity: &'a WindowsDirectoryPin,
    generation_before: u64,
    generation_after: u64,
    record_count: usize,
    at_unix_ms: u64,
    elicited: DurableRebindElicitation<'a>,
    profiles: &'a [ProfileRepin],
}

pub(crate) fn descriptor_parts(sddl: &str) -> (&str, Vec<&str>) {
    let mut parts = sddl.split('(');
    let prefix = parts.next().unwrap_or_default();
    let mut aces: Vec<_> = parts.collect();
    // Order does not affect the two explicit allows. Windows can set its
    // auto-inherited marker (AI) on a protected DACL that inherits no entries.
    aces.sort_unstable();
    (prefix.strip_suffix("AI").unwrap_or(prefix), aces)
}

struct PrivateDirectories {
    user: String,
    descriptor: String,
}

impl PrivateDirectories {
    fn read() -> Result<Self, RebindRefusal> {
        Ok(Self {
            user: cerebellum_windows::current_process_token_user_sid()
                .map_err(RebindRefusal::Io)?,
            descriptor: windows_fs::private_directory_descriptor().map_err(RebindRefusal::Io)?,
        })
    }

    fn check(
        &self,
        path: &Path,
        owner: io::Result<String>,
        dacl: impl FnOnce() -> io::Result<String>,
        expected: &str,
    ) -> Result<(), RebindRefusal> {
        if owner.map_err(RebindRefusal::Io)? != self.user {
            let basename = path.file_name().unwrap_or(path.as_os_str());
            return Err(RebindRefusal::Io(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "{}: its owner is not the signed-in user",
                    basename.to_string_lossy()
                ),
            )));
        }
        if descriptor_parts(&dacl().map_err(RebindRefusal::Io)?) != descriptor_parts(expected) {
            return Err(RebindRefusal::Io(io::ErrorKind::PermissionDenied.into()));
        }
        Ok(())
    }

    fn check_profile(&self, held: &windows_fs::HeldProfile) -> Result<(), RebindRefusal> {
        self.check(
            held.path(),
            held.owner_sid(),
            || held.owner_and_dacl(),
            &self.descriptor,
        )
    }

    fn check_root(&self, held: &windows_fs::HeldRoot) -> Result<(), RebindRefusal> {
        self.check(
            held.path(),
            held.owner_sid(),
            || held.owner_and_dacl(),
            &self.descriptor,
        )
    }

    fn append_record(
        &self,
        root: &windows_fs::HeldRoot,
        record: &WindowsRebindRecord<'_>,
        sync: impl FnOnce(&File) -> io::Result<()>,
    ) -> Result<(), RebindRefusal> {
        let mut bytes = serde_json::to_vec(record).map_err(|error| {
            RebindRefusal::Io(io::Error::new(io::ErrorKind::InvalidData, error))
        })?;
        bytes.push(b'\n');
        let log = root
            .append_file_no_follow(OsStr::new(PROFILE_ROOT_REBINDS_FILE))
            .map_err(RebindRefusal::Io)?;
        if log.link_count().map_err(RebindRefusal::Io)? != 1 {
            return Err(RebindRefusal::Io(io::ErrorKind::InvalidData.into()));
        }
        let expected = windows_fs::private_file_security().map_err(RebindRefusal::Io)?;
        self.check(
            Path::new(PROFILE_ROOT_REBINDS_FILE),
            log.owner_sid(),
            || log.owner_and_dacl(),
            &expected,
        )?;
        log.file().write_all(&bytes).map_err(RebindRefusal::Io)?;
        sync(log.file()).map_err(RebindRefusal::Io)
    }
}

fn basename(target: &str) -> Result<&str, RebindRefusal> {
    let mut components = Path::new(target).components();
    match (components.next(), components.next(), components.next()) {
        (Some(Component::Normal(parent)), Some(Component::Normal(name)), None)
            if parent == "profiles" =>
        {
            name.to_str().ok_or(RebindRefusal::MalformedRegistry)
        }
        _ => Err(RebindRefusal::MalformedRegistry),
    }
}

fn native_refusal(error: windows_fs::OpenError) -> RebindRefusal {
    rebind_root_refusal(RootError::from(error))
}

fn account(names: &[&str], parent: Option<&windows_fs::HeldProfile>) -> Result<(), RebindRefusal> {
    let readings = match parent {
        Some(parent) => parent.read_entries().map_err(RebindRefusal::Io)?,
        None => Vec::new(),
    };
    let mut entries = Vec::new();
    for entry in &readings {
        let kind = if entry.is_reparse_point() {
            EntryKind::ReparsePoint
        } else if entry.is_directory() {
            EntryKind::Directory
        } else {
            EntryKind::File
        };
        let name = match (entry.name.to_str(), kind) {
            (Some(name), _) => name,
            (None, EntryKind::File) => continue,
            (None, _) => return Err(RebindRefusal::RootUnstable),
        };
        entries.push((name, kind));
    }
    account_directories(names, &entries, |a, b| {
        windows_fs::path_order(a, b).unwrap_or_else(|| a.cmp(b))
    })
    .map_err(|error| match error {
        DirectoryRefusal::ReparsePoint => RebindRefusal::RootUnstable,
        DirectoryRefusal::Unaccounted { missing, unlisted } => {
            RebindRefusal::ProfileDirectoryMismatch {
                missing: missing.into_iter().map(str::to_owned).collect(),
                unaccounted: unlisted.into_iter().map(str::to_owned).collect(),
                record_count: names.len(),
            }
        }
    })
}

struct Inspected {
    document: RegistryDocument,
    report: WindowsRebindReport,
    profile_holds: Vec<windows_fs::HeldProfile>,
    profiles_parent: Option<windows_fs::HeldProfile>,
}

impl ProfileRegistry {
    pub(crate) fn rebind_windows_from_preview(
        &self,
        provenance: &RebindProvenance,
        expected: &WindowsRebindReport,
        before_deadline: impl Fn() -> bool,
    ) -> Result<WindowsRebindReport, RebindRefusal> {
        self.commit_windows_rebind(provenance, expected, File::sync_all, before_deadline)
    }

    fn windows_rebind_root(
        &self,
        private: &PrivateDirectories,
    ) -> Result<windows_fs::HeldRoot, RebindRefusal> {
        let held = windows_fs::HeldRoot::open_for_security_read_with_alias_reading(
            self.root.canonical_path(),
            false,
            require_windows_root_path,
        )
        .map_err(native_refusal)?;
        if held.read_identity().map_err(native_refusal)? != self.root.identity {
            return Err(RebindRefusal::RootUnstable);
        }
        // The lock itself writes into the root, so check that the directory
        // is private before creating even a lock file there.
        private.check_root(&held)?;
        Ok(held)
    }

    fn inspect_windows_rebind_locked(
        &self,
        root: &windows_fs::HeldRoot,
        private: &PrivateDirectories,
        expected: Option<&WindowsRebindReport>,
    ) -> Result<Inspected, RebindRefusal> {
        let document = self.read_rebind_document()?;
        self.inspect_windows_rebind_document(root, private, document, expected)
    }

    fn inspect_windows_rebind_document(
        &self,
        root: &windows_fs::HeldRoot,
        private: &PrivateDirectories,
        document: RegistryDocument,
        expected: Option<&WindowsRebindReport>,
    ) -> Result<Inspected, RebindRefusal> {
        let DocumentRootIdentity::Windows(old_identity) = &document.managed_root_identity;
        let new_identity = self
            .current_root_identity()
            .map_err(rebind_registry_error)?;
        if expected.is_some_and(|expected| {
            expected.old_identity != *old_identity
                || expected.new_identity != new_identity
                || expected.generation_before != document.generation
        }) {
            return Err(RebindRefusal::RootUnstable);
        }
        if old_identity.verify(&new_identity).is_ok() {
            return Err(RebindRefusal::AlreadyBound);
        }
        Self::validate_document_records(&document).map_err(rebind_registry_error)?;
        private.check_root(root)?;
        let parent = root
            .inspect_profile_for_security_read(Path::new("profiles"))
            .map_err(native_refusal)?;
        if let Some(parent) = &parent {
            private.check_profile(parent)?;
        }
        let names = document
            .records
            .values()
            .map(|record| basename(&record.target))
            .collect::<Result<Vec<_>, _>>()?;
        account(&names, parent.as_ref())?;

        let mut profiles = Vec::new();
        let mut holds = Vec::new();
        for (index, ((id, record), name)) in document.records.iter().zip(names).enumerate() {
            let old_pin = record
                .windows_pin
                .clone()
                .ok_or(RebindRefusal::MalformedRegistry)?;
            let held = root
                .inspect_profile_for_security_read(&Path::new("profiles").join(name))
                .map_err(native_refusal)?
                .ok_or(RebindRefusal::RootUnstable)?;
            let new_pin = WindowsDirectoryPin::from_profile(&held).map_err(rebind_root_refusal)?;
            if new_pin.volume_serial != new_identity.volume_serial {
                return Err(RebindRefusal::RootUnstable);
            }
            let repin = ProfileRepin {
                record_id: id.clone(),
                old_pin,
                new_pin,
            };
            if let Some(expected) = expected {
                if expected.profiles.get(index) != Some(&repin) {
                    return Err(RebindRefusal::RootUnstable);
                }
            }
            private.check_profile(&held)?;
            profiles.push(repin);
            if expected.is_some() {
                holds.push(held);
            }
        }

        let generation_after = document.generation.checked_add(1).ok_or_else(|| {
            RebindRefusal::Io(io::Error::new(
                io::ErrorKind::InvalidData,
                "profile registry generation cannot advance",
            ))
        })?;
        let report = WindowsRebindReport {
            root: RebindReport {
                old_identity: old_identity.clone(),
                new_identity,
                generation_before: document.generation,
                generation_after,
                record_count: profiles.len(),
            },
            profiles,
        };
        if expected.is_some_and(|expected| expected != &report) {
            return Err(RebindRefusal::RootUnstable);
        }
        Ok(Inspected {
            document,
            report,
            profile_holds: holds,
            profiles_parent: parent,
        })
    }

    #[cfg(windows_agent_browser_reviewed)]
    pub(in crate::profile) fn preview_windows_rebind_snapshot(
        &self,
        document: RegistryDocument,
    ) -> Result<WindowsRebindReport, RebindRefusal> {
        let private = PrivateDirectories::read()?;
        let root = self.windows_rebind_root(&private)?;
        Ok(self
            .inspect_windows_rebind_document(&root, &private, document, None)?
            .report)
    }

    pub(in crate::profile) fn preview_windows_rebind(
        &self,
    ) -> Result<WindowsRebindReport, RebindRefusal> {
        let private = PrivateDirectories::read()?;
        let root = self.windows_rebind_root(&private)?;
        let _slot = self.acquire_rebind_slot_lock()?;
        Ok(self
            .inspect_windows_rebind_locked(&root, &private, None)?
            .report)
    }

    pub(crate) fn sweep_windows_rebind_staging(&self) -> Result<(), RebindRefusal> {
        let private = PrivateDirectories::read()?;
        let root = self.windows_rebind_root(&private)?;
        let directory = windows_fs::HeldRoot::open_for_entry_access(root.path(), false)
            .map_err(native_refusal)?;
        self.sweep_held_windows_rebind_staging(&directory)
    }

    fn sweep_held_windows_rebind_staging(
        &self,
        directory: &windows_fs::HeldRoot,
    ) -> Result<(), RebindRefusal> {
        let entries = directory.entry_readings().map_err(RebindRefusal::Io)?;
        let mut staging = entries
            .into_iter()
            .filter(|entry| {
                !entry.is_directory()
                    && !entry.is_reparse_point()
                    && entry
                        .name
                        .to_str()
                        .is_some_and(|name| is_private_staging_name(name, REGISTRY_FILE))
            })
            .peekable();
        if staging.peek().is_none() {
            return Ok(());
        }
        // A live rebind holds the same slot from before staging through publish.
        let _slot = self.acquire_rebind_slot_lock()?;
        // Check the handle that deletion will use, not a new lookup of its path.
        let held = windows_fs::directory_identity(directory.file()).map_err(native_refusal)?;
        if held.file != self.root.identity {
            return Err(RebindRefusal::RootUnstable);
        }
        for entry in staging {
            let _ = directory.remove_file_no_follow(&entry.name);
        }
        Ok(())
    }

    #[cfg(windows_agent_browser_reviewed)]
    pub(crate) fn rebind_windows_confirmed(
        &self,
        provenance: &RebindProvenance,
        confirm: impl FnOnce(&WindowsRebindReport) -> bool,
    ) -> Result<WindowsRebindReport, RebindRefusal> {
        self.commit_windows_rebind_confirmed_with_staged_dacl_read(
            provenance,
            None,
            File::sync_all,
            || true,
            |staged| staged.owner_and_dacl(),
            confirm,
        )
    }

    pub(in crate::profile) fn commit_windows_rebind(
        &self,
        provenance: &RebindProvenance,
        expected: &WindowsRebindReport,
        sync: impl FnOnce(&File) -> io::Result<()>,
        before_deadline: impl Fn() -> bool,
    ) -> Result<WindowsRebindReport, RebindRefusal> {
        self.commit_windows_rebind_with_staged_dacl_read(
            provenance,
            expected,
            sync,
            before_deadline,
            |staged| staged.owner_and_dacl(),
        )
    }

    fn commit_windows_rebind_with_staged_dacl_read(
        &self,
        provenance: &RebindProvenance,
        expected: &WindowsRebindReport,
        sync: impl FnOnce(&File) -> io::Result<()>,
        before_deadline: impl Fn() -> bool,
        read_staged_dacl: impl FnOnce(&windows_fs::StagedFile<'_>) -> io::Result<String>,
    ) -> Result<WindowsRebindReport, RebindRefusal> {
        self.commit_windows_rebind_confirmed_with_staged_dacl_read(
            provenance,
            Some(expected),
            sync,
            before_deadline,
            read_staged_dacl,
            |_| true,
        )
    }

    fn commit_windows_rebind_confirmed_with_staged_dacl_read(
        &self,
        provenance: &RebindProvenance,
        expected: Option<&WindowsRebindReport>,
        sync: impl FnOnce(&File) -> io::Result<()>,
        before_deadline: impl Fn() -> bool,
        read_staged_dacl: impl FnOnce(&windows_fs::StagedFile<'_>) -> io::Result<String>,
        confirm: impl FnOnce(&WindowsRebindReport) -> bool,
    ) -> Result<WindowsRebindReport, RebindRefusal> {
        let private = PrivateDirectories::read()?;
        let root = self.windows_rebind_root(&private)?;
        let _slot = self.acquire_rebind_slot_lock()?;
        let Inspected {
            mut document,
            report,
            profile_holds,
            profiles_parent,
        } = self.inspect_windows_rebind_locked(&root, &private, expected)?;
        if !confirm(&report) {
            return Err(RebindRefusal::RootUnstable);
        }
        if !before_deadline() {
            return Err(RebindRefusal::Io(io::ErrorKind::TimedOut.into()));
        }
        private.append_record(
            &root,
            &WindowsRebindRecord {
                schema: PROFILE_ROOT_REBIND_RECORD_SCHEMA,
                old_identity: &report.old_identity,
                new_identity: &report.new_identity,
                generation_before: report.generation_before,
                generation_after: report.generation_after,
                record_count: report.record_count,
                at_unix_ms: provenance.at_unix_ms,
                elicited: DurableRebindElicitation {
                    ask_id: &provenance.ask_id,
                    conversation_key: &provenance.conversation_key,
                },
                profiles: &report.profiles,
            },
            sync,
        )?;
        document.managed_root_identity = DocumentRootIdentity::Windows(report.new_identity.clone());
        document.generation = report.generation_after;
        for profile in &report.profiles {
            let record = document
                .records
                .get_mut(&profile.record_id)
                .expect("inspected registry record");
            record.windows_pin = Some(profile.new_pin.clone());
            record.integrity = record_integrity(record);
        }
        let bytes = self
            .document_write_bytes(document)
            .map_err(rebind_registry_error)?;
        self.root
            .target_path(Path::new(REGISTRY_FILE), true)
            .map_err(rebind_root_refusal)?;
        let staged = root
            .stage_private_file(OsStr::new(REGISTRY_FILE), &bytes)
            .map_err(RebindRefusal::Io)?;
        // Holding directory handles prevents ordinary replacement by name,
        // not security changes on the same objects. Read them at commit.
        private.check_root(&root)?;
        if let Some(parent) = &profiles_parent {
            private.check_profile(parent)?;
        }
        for profile in &profile_holds {
            private.check_profile(profile)?;
        }
        if !before_deadline() {
            return Err(RebindRefusal::Io(io::ErrorKind::TimedOut.into()));
        }
        // A security-only open can change the file's permissions even while
        // the staged file denies sharing of read, write and delete access.
        private.check(
            Path::new(REGISTRY_FILE),
            staged.owner_sid(),
            || read_staged_dacl(&staged),
            &windows_fs::private_file_security().map_err(RebindRefusal::Io)?,
        )?;
        // Check before publish: the staged security reads can outlast the approval.
        if !before_deadline() {
            return Err(RebindRefusal::Io(io::ErrorKind::TimedOut.into()));
        }
        staged.publish().map_err(RebindRefusal::Io)?;
        drop((profile_holds, profiles_parent));
        Ok(report)
    }
}

#[cfg(test)]
mod tests;
