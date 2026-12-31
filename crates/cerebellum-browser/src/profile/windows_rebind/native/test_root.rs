use super::*;
use crate::profile::{
    stamped_bind_context, BindFacts, HeldManagedRoot, ProfileLifecycle, RegistryConfig,
    RegistryRecord,
};
use std::{
    fs,
    path::PathBuf,
    sync::{
        atomic::{AtomicU64, Ordering as AtomicOrdering},
        Arc,
    },
};

pub struct Fixture {
    pub scratch: PathBuf,
    pub(super) old: PathBuf,
    pub restored: PathBuf,
    pub(super) records: Vec<RegistryRecord>,
}

impl Fixture {
    pub fn target_basenames(&self) -> impl Iterator<Item = &str> {
        self.records
            .iter()
            .map(|record| basename(&record.target).unwrap())
    }
    #[expect(
        clippy::new_without_default,
        reason = "creating a native profile fixture should be explicit"
    )]
    pub fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let scratch = std::env::temp_dir().join(format!(
            "ck-profile-rebind-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, AtomicOrdering::Relaxed)
        ));
        fs::create_dir(&scratch).unwrap();
        let scratch = fs::canonicalize(scratch).unwrap();
        let old = scratch.join("old");
        let restored = scratch.join("restored");
        let held = HeldManagedRoot::open_windows(&old, true).unwrap();
        let registry = ProfileRegistry::from_held_root(
            held,
            RegistryConfig {
                uuid_protocol_compatible: true,
                ..RegistryConfig::default()
            },
        )
        .unwrap();
        let records = ["project-one", "project-two"]
            .iter()
            .map(|project| {
                let context = stamped_bind_context(BindFacts {
                    principal: "direct:agent".into(),
                    conversation_key: "conversation".into(),
                    agent_project_id: (*project).into(),
                    session_kind: Some("primary".into()),
                    session_kind_attested: true,
                    profile_disposition: Some("durable".into()),
                    effective_capability_scope: Some(vec!["browser.navigate".into()]),
                    provenance: "daemon_attested_spec_a".into(),
                })
                .unwrap();
                let (record, held) = registry.create_durable_record(&context).unwrap();
                fs::write(held.path().join("Preferences"), project.as_bytes()).unwrap();
                record
            })
            .collect();
        Self {
            scratch,
            old,
            restored,
            records,
        }
    }

    #[cfg(test)]
    pub(super) fn move_root(&self) {
        fs::rename(&self.old, &self.restored).unwrap();
    }

    pub fn copy_root(&self) {
        let root = HeldManagedRoot::open_windows(&self.restored, true).unwrap();
        for record in &self.records {
            let path = Path::new(&record.target);
            let profile = root.native.create_profile(path).unwrap();
            fs::copy(
                self.old.join(path).join("Preferences"),
                profile.path().join("Preferences"),
            )
            .unwrap();
        }
        fs::copy(
            self.old.join(REGISTRY_FILE),
            self.restored.join(REGISTRY_FILE),
        )
        .unwrap();
    }

    #[cfg(test)]
    pub(super) fn open(&self) -> ProfileRegistry {
        ProfileRegistry::open(&self.restored).unwrap()
    }

    pub fn bytes(&self) -> Vec<u8> {
        fs::read(self.restored.join(REGISTRY_FILE)).unwrap()
    }

    #[cfg(test)]
    pub(super) fn assert_opens(&self, registry: &ProfileRegistry) {
        let document = registry.read_document().unwrap().unwrap();
        assert_eq!(document.records.len(), self.records.len());
        for original in &self.records {
            let record = &document.records[&original.project_id];
            let held = registry.open_pinned_profile(record, false).unwrap();
            let mut unchanged = original.clone();
            unchanged.windows_pin = record.windows_pin.clone();
            unchanged.integrity = record_integrity(&unchanged);
            assert_eq!(record, &unchanged);
            assert_eq!(
                fs::read(held.path().join("Preferences")).unwrap(),
                original.project_id.as_bytes()
            );
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.scratch);
    }
}

impl Fixture {
    pub fn profiles(&self) -> crate::profile::managed::Profiles {
        let mut profiles = crate::profile::managed::Profiles::new().with_isolated_storage(true);
        profiles.set_profile_lifecycle(Arc::new(ProfileLifecycle::open(&self.restored).unwrap()));
        crate::profile::managed::windows_rebind_pending::fixture::with_store(
            &mut profiles,
            &self.scratch,
        );
        profiles
    }
}
