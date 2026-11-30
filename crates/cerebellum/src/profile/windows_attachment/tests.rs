use super::*;
use crate::profile::{BindFacts, DurableResolution, RegistryConfig, StampedBindContext};
use std::{fs, path::PathBuf};

fn supervisor(ticks: u64) -> SupervisorGeneration {
    SupervisorGeneration::from_windows_filetime(110, ticks)
}

#[test]
fn windows_profile_attachment_round_trips_the_exact_launch_tuple() {
    let value = WindowsAttachment::new("holder-one", "attempt-one", supervisor(42)).unwrap();
    assert_eq!(
        parse(&value.id, &value.process),
        Some(("holder-one", "attempt-one", 110, 42))
    );
    assert_ne!(
        parse(&value.id, &value.process),
        Some(("holder-two", "attempt-one", 110, 42))
    );
    assert_ne!(
        parse(&value.id, &value.process),
        Some(("holder-one", "attempt-two", 110, 42))
    );
    assert_ne!(
        parse(&value.id, &value.process),
        Some(("holder-one", "attempt-one", 110, 43))
    );
}

#[test]
fn windows_profile_attachment_rejects_legacy_malformed_and_truncated_evidence() {
    let valid = WindowsAttachment::new("holder-one", "attempt-one", supervisor(42)).unwrap();
    for id in [
        "attachment-1",
        "windows-launch-v1:holder-one",
        "windows-launch-v1:holder-one:",
        "windows-launch-v1:holder-one:attempt-one:extra",
        "windows-launch-v2:holder-one:attempt-one",
    ] {
        assert!(parse(id, &valid.process).is_none(), "{id}");
    }
    for start_token in [
        "s8-1",
        "windows-launch-v1:",
        "windows-launch-v1:+42",
        "windows-launch-v1:42:0",
        "windows-launch-v1:18446744073709551616",
    ] {
        let process = ProcessIdentity {
            pid: 110,
            start_token: start_token.to_owned(),
        };
        assert!(parse(&valid.id, &process).is_none(), "{start_token}");
    }
}

struct Attached {
    lifecycle: Option<ProfileLifecycle>,
    root: PathBuf,
    directory: PathBuf,
}

impl Attached {
    fn new() -> Self {
        let mut nonce = [0; 8];
        getrandom::getrandom(&mut nonce).unwrap();
        let root = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("ck-attach-{:016x}", u64::from_le_bytes(nonce)));
        fs::create_dir(&root).unwrap();
        let lifecycle = ProfileLifecycle::open_with_config(
            &root,
            RegistryConfig {
                uuid_protocol_compatible: true,
                ..RegistryConfig::default()
            },
        )
        .unwrap();
        let context = StampedBindContext::validate(BindFacts {
            principal: "direct:agent".into(),
            conversation_key: "fixture-conversation".into(),
            agent_project_id: "fixture-project".into(),
            session_kind: Some("primary".into()),
            session_kind_attested: true,
            profile_disposition: Some("durable".into()),
            effective_capability_scope: Some(vec!["browser.navigate".into()]),
            provenance: "daemon_attested_spec_a".into(),
        })
        .unwrap();
        let (_, held) = lifecycle.registry.create_durable_record(&context).unwrap();
        let directory = held.path().to_owned();
        let identity = WindowsAttachment::new("holder-one", "attempt-one", supervisor(42)).unwrap();
        lifecycle
            .registry
            .update_record("fixture-project", |record| {
                record.state = ProfileState::Attached;
                record.attachment_id = Some(identity.id.clone());
                record.process = Some(identity.process.clone());
                Ok(())
            })
            .unwrap();
        drop(held);
        Self {
            lifecycle: Some(lifecycle),
            root,
            directory,
        }
    }

    fn recover(
        &self,
        holder: &str,
        generation: SupervisorGeneration,
        proof: impl FnOnce(&str) -> bool,
        still_gone: &dyn Fn() -> bool,
    ) -> Result<(), RegistryError> {
        self.lifecycle.as_ref().unwrap().recover_windows_attachment(
            &self.directory,
            holder,
            generation,
            proof,
            still_gone,
        )
    }

    fn state(&self) -> ProfileState {
        let DurableResolution::TrustworthyExisting(record) = self
            .lifecycle
            .as_ref()
            .unwrap()
            .registry
            .resolve_durable("fixture-project")
            .unwrap()
        else {
            panic!("fixture lost its durable registry record");
        };
        record.state
    }
}

impl Drop for Attached {
    fn drop(&mut self) {
        drop(self.lifecycle.take());
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[cfg(feature = "windows-browser-release")]
#[test]
fn windows_capture_recovery_requires_attachment_holder_and_directory_identity() {
    let mut fixture = Attached::new();
    let lifecycle = fixture.lifecycle.as_mut().unwrap();
    let context = StampedBindContext::validate(BindFacts {
        principal: "direct:agent".into(),
        conversation_key: "capture-conversation".into(),
        agent_project_id: "capture-project".into(),
        session_kind: Some("primary".into()),
        session_kind_attested: true,
        profile_disposition: Some("durable".into()),
        effective_capability_scope: Some(vec!["browser.capture_login".into()]),
        provenance: "daemon_attested_spec_a".into(),
    })
    .unwrap();
    let (uuid, held) = lifecycle
        .create_disposable(&context, Some("profiles/profile-a1".into()))
        .unwrap();
    let directory = held.path().to_owned();
    let attachment =
        WindowsAttachment::new("capture-holder", "capture-a1", supervisor(42)).unwrap();
    lifecycle
        .registry
        .update_record_by_uuid(&uuid, |record| {
            record.state = ProfileState::Attached;
            record.attachment_id = Some(attachment.id.clone());
            record.process = Some(attachment.process.clone());
            Ok(())
        })
        .unwrap();
    drop(held);
    let mut recover = |holder, attempt, generation, gone| {
        lifecycle.delete_recovered_windows_capture(
            &directory,
            &uuid,
            holder,
            attempt,
            generation,
            &|| gone,
        )
    };
    assert!(recover("different-holder", "capture-a1", supervisor(42), true).is_err());
    assert!(recover("capture-holder", "capture-a2", supervisor(42), true).is_err());
    assert!(recover("capture-holder", "capture-a1", supervisor(43), true).is_err());
    assert!(recover("capture-holder", "capture-a1", supervisor(42), false).is_err());
    let original = directory.with_file_name("original-a1");
    fs::rename(&directory, &original).unwrap();
    fs::create_dir(&directory).unwrap();
    fs::write(directory.join("replacement"), b"unchanged").unwrap();
    assert!(recover("capture-holder", "capture-a1", supervisor(42), true).is_err());
    assert_eq!(
        fs::read(directory.join("replacement")).unwrap(),
        b"unchanged"
    );
    fs::remove_dir_all(&directory).unwrap();
    fs::rename(original, &directory).unwrap();
    recover("capture-holder", "capture-a1", supervisor(42), true).unwrap();
    assert!(!directory.exists());
    assert!(
        fixture.directory.exists(),
        "capture cleanup must not touch the other profile"
    );
}

#[test]
fn windows_profile_attachment_requires_the_exact_holder_attempt_and_filetime() {
    let fixture = Attached::new();
    assert!(fixture
        .recover("holder-two", supervisor(42), |_| true, &|| true)
        .is_err());
    assert!(fixture
        .recover("holder-one", supervisor(43), |_| true, &|| true)
        .is_err());
    assert!(fixture
        .recover(
            "holder-one",
            supervisor(42),
            |attempt| attempt == "attempt-two",
            &|| true
        )
        .is_err());
    assert_eq!(fixture.state(), ProfileState::Attached);
    fixture
        .recover(
            "holder-one",
            supervisor(42),
            |attempt| attempt == "attempt-one",
            &|| true,
        )
        .unwrap();
    assert_eq!(fixture.state(), ProfileState::Released);
}

#[test]
fn windows_profile_attachment_rechecks_the_holder_after_reading_journal_proof() {
    use std::cell::Cell;
    let fixture = Attached::new();
    let gone = Cell::new(true);
    assert!(fixture
        .recover(
            "holder-one",
            supervisor(42),
            |_| {
                gone.set(false);
                true
            },
            &|| gone.get()
        )
        .is_err());
    assert_eq!(fixture.state(), ProfileState::Attached);
}
