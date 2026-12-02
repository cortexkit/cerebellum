use super::*;
use std::os::unix::net::UnixStream;

fn thread(tid: u32, start_ticks: u64) -> ProcessThread {
    ProcessThread {
        tid,
        start_ticks,
        tracer_pid: 0,
    }
}

#[test]
fn parent_requires_a_strictly_older_nonleader_thread() {
    let leader = thread(10, 80);
    assert!(require_parent_thread(10, 100, &[leader, thread(11, 99)]).is_ok());
    for threads in [&[leader][..], &[leader, thread(11, 100), thread(12, 101)]] {
        assert!(require_parent_thread(10, 100, threads).is_err());
    }
}

#[test]
fn parent_refuses_tracing_and_the_three_loader_overrides() {
    let leader = thread(10, 80);
    assert!(require_clean_parent(&[leader], b"OTHER=LD_PRELOAD\0LD_DEBUG=\0").is_ok());
    assert!(require_clean_parent(
        &[ProcessThread {
            tracer_pid: 42,
            ..leader
        }],
        b""
    )
    .is_err());
    for env in [
        &b"LD_PRELOAD=\0"[..],
        b"LD_AUDIT=x\0",
        b"LD_LIBRARY_PATH=:\0",
    ] {
        assert!(require_clean_parent(&[leader], env).is_err());
    }
}

#[test]
fn parent_refuses_a_traced_nonleader_even_if_another_thread_predates_the_host() {
    let mut launch = ParentLaunchReadings {
        threads: vec![thread(10, 80), thread(11, 90), thread(12, 120)],
        environment: vec![],
    };
    assert!(launch.require(10, Some(100)).is_ok());
    launch.threads[2].tracer_pid = 42;
    assert_eq!(
        launch.require(10, Some(100)).unwrap_err().to_string(),
        "launching process is traced or has loader overrides"
    );
}

#[test]
fn pre_connect_refuses_when_the_older_nonleader_has_exited() {
    let pid = std::process::id();
    let process = ParentProcess::observe(pid, PidFd::open_process(pid).unwrap()).unwrap();
    let attestation = PlatformParentAttestation::Linux {
        v: AttestationV1,
        browser: crate::LinuxBrowser::Chromium,
        pid,
        start_ticks: process.start_ticks,
        package: crate::LinuxPackage {
            manager: crate::LinuxPackageManager::Dpkg,
            name: "chromium".into(),
            version: "test".into(),
        },
    };
    let evidence = ParentEvidence {
        process,
        thread_start_before: required_thread_order(&attestation, 100),
        attestation: attestation.into(),
    };
    let recheck = |nonleader| {
        evidence.check_before_connect_with(
            || pid,
            |observed_pid| {
                assert_eq!(observed_pid, pid);
                Ok(ParentLaunchReadings {
                    threads: vec![thread(pid, 80), nonleader],
                    environment: vec![],
                })
            },
        )
    };
    assert!(recheck(thread(pid + 1, 90)).is_ok());
    assert_eq!(
        recheck(thread(pid + 2, 101)).unwrap_err().to_string(),
        "no non-leader parent thread predates the host"
    );
}

#[test]
fn peer_refuses_loader_environment_variables_regardless_of_value() {
    assert!(require_peer_environment(b"OTHER=LD_PRELOAD=x\0NOT_LD_AUDIT=\xff\0").is_ok());
    for env in [
        &b"LD_PRELOAD=x\0"[..],
        b"OTHER=\xff\0LD_AUDIT=\0",
        b"LD_DEBUG=\0",
    ] {
        assert!(require_peer_environment(env).is_err());
    }
}

#[test]
fn same_process_generation_is_not_enough_when_the_image_changed() {
    let stat = ProcessStat {
        parent_pid: 8,
        start_ticks: 100,
    };
    assert!(require_same_peer(stat, stat, (1, 2), (1, 2)).is_ok());
    assert!(require_same_peer(stat, stat, (1, 2), (2, 2)).is_err());
    assert!(require_same_peer(stat, stat, (1, 2), (1, 3)).is_err());
}

#[test]
fn peer_observation_keeps_read_errors_distinct_from_wrong_user_and_kernel_floor() {
    use std::error::Error;

    let error = io::Error::new(io::ErrorKind::Unsupported, "unsupported peer pidfd");
    let observation = PeerObservationError::Observation(error);
    assert_eq!(
        observation.to_string(),
        "could not observe socket peer: unsupported peer pidfd"
    );
    assert!(!observation.to_string().contains("needs Linux 6.5+"));
    assert!(observation.source().is_some());
    assert_eq!(
        PeerObservationError::WrongUser.to_string(),
        "socket peer has a different UID"
    );
    assert!(PeerObservationError::WrongUser.source().is_none());
}

#[test]
fn socket_pidfd_names_the_credential_pid_not_a_substituted_pid() {
    probe_kernel().unwrap();
    let (socket, _other) = UnixStream::pair().unwrap();
    let peer = observe_peer(&socket).unwrap();
    assert_eq!(peer.pid, std::process::id());
    assert!(require_pid(&peer.pidfd, peer.pid).is_ok());
    assert!(require_pid(&peer.pidfd, peer.pid + 1).is_err());
    assert!(require_live(&peer.pidfd).is_ok());
}

#[test]
fn deleted_exe_link_refuses_even_if_the_original_path_is_allowed() {
    let path = Path::new("/opt/google/chrome/chrome");
    assert!(require_named_image(path).is_ok());
    let deleted = Path::new("/opt/google/chrome/chrome (deleted)");
    let error = require_named_image(deleted).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    assert!(!error.to_string().contains("needs Linux 6.5+"));
}

#[test]
fn post_hello_requires_all_native_parent_fields_to_match() {
    use crate::{LinuxBrowser, LinuxPackage, LinuxPackageManager, ParentAttestation};

    let native =
        |browser, pid, start_ticks, name: &str, version: &str| PlatformParentAttestation::Linux {
            v: AttestationV1,
            browser,
            pid,
            start_ticks,
            package: LinuxPackage {
                manager: LinuxPackageManager::Dpkg,
                name: name.into(),
                version: version.into(),
            },
        };
    let browser = LinuxBrowser::Chromium;
    let observed = native(browser, 123, 456, "chromium", "2:132.0~deb12u1");
    assert!(require_matching_parent(&observed.clone().into(), observed.clone()).is_ok());
    for claimed in [
        native(browser, 124, 456, "chromium", "2:132.0~deb12u1"),
        native(browser, 123, 457, "chromium", "2:132.0~deb12u1"),
        native(
            LinuxBrowser::GoogleChrome,
            123,
            456,
            "chromium",
            "2:132.0~deb12u1",
        ),
        native(browser, 123, 456, "google-chrome-stable", "2:132.0~deb12u1"),
        native(browser, 123, 456, "chromium", "2:132.0~deb12u2"),
    ] {
        assert!(require_matching_parent(&claimed.into(), observed.clone()).is_err());
    }
    let legacy = ParentAttestation {
        team_id: None,
        probe_cdhash: None,
        pid: 123,
        start_time_micros: 456,
    };
    assert!(require_matching_parent(&legacy.into(), observed).is_err());
}

#[test]
fn signed_test_parent_is_admitted_only_with_the_test_feature_and_role() {
    use ed25519_dalek::SigningKey;
    use std::fs::{self, OpenOptions};
    use std::os::unix::fs::OpenOptionsExt;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn image_with_trailer(signer: &SigningKey, role: PeerRole) -> File {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = Path::new("/tmp").join(format!(
            "cerebellum-bridge-image-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .unwrap();
        fs::remove_file(path).unwrap();
        peer_trailer::append(&mut file, signer, role, TARGET, "1.0.0").unwrap();
        file
    }

    let key = peer_trailer::parse_public_key(peer_trailer::TEST_PEER_PUBLIC_KEY_HEX).unwrap();
    let seed = [
        0x9d, 0x61, 0xb1, 0x9d, 0xef, 0xfd, 0x5a, 0x60, 0xba, 0x84, 0x4a, 0xf4, 0x92, 0xec, 0x2c,
        0xc4, 0x44, 0x49, 0xc5, 0x69, 0x7b, 0x32, 0x69, 0x19, 0x70, 0x3b, 0xac, 0x03, 0x1c, 0xae,
        0x7f, 0x60,
    ];
    let test_signer = SigningKey::from_bytes(&seed);
    assert_eq!(test_signer.verifying_key(), key);
    let other_signer = SigningKey::from_bytes(&[1; 32]);
    let pid = std::process::id();
    let mut candidate = ParentProcess {
        pid,
        pidfd: PidFd::open_process(pid).unwrap(),
        start_ticks: 1234,
        image: image_with_trailer(&test_signer, PeerRole::TestParent),
        path: "/not/a/packaged/browser".into(),
    };
    let result = candidate.attest(&key, 2000);
    #[cfg(feature = "bridge-test-identities")]
    assert_eq!(
        result.unwrap(),
        PlatformParentAttestation::LinuxTest {
            v: AttestationV1,
            pid,
            start_ticks: 1234
        }
    );
    #[cfg(not(feature = "bridge-test-identities"))]
    assert!(result.is_err());

    candidate.image = image_with_trailer(&test_signer, PeerRole::Host);
    assert!(candidate.attest(&key, 2000).is_err());
    candidate.image = image_with_trailer(&other_signer, PeerRole::TestParent);
    assert!(candidate.attest(&key, 2000).is_err());
    assert!(candidate
        .attest(&other_signer.verifying_key(), 2000)
        .is_err());
}
