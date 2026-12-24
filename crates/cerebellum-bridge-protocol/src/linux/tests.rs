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
    assert!(!observation.to_string().contains("needs Linux"));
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
    // Without SO_PEERPIDFD this process would count as started too late.
    let peer = observe_peer(&socket, 0).unwrap();
    assert_eq!(peer.must_predate, None);
    assert_eq!(peer.pid, std::process::id());
    assert!(require_pid(&peer.pidfd, peer.pid).is_ok());
    assert!(require_pid(&peer.pidfd, peer.pid + 1).is_err());
    assert!(require_live(&peer.pidfd).is_ok());
}

const ENOPROTOOPT: i32 = 92;
const EINVAL: i32 = 22;
const EPERM: i32 = 1;

fn credentials(pid: u32) -> PeerCredentials {
    PeerCredentials {
        pid: pid.try_into().unwrap(),
        uid: read_effective_uid(),
        gid: 0,
    }
}

#[test]
fn another_user_is_refused_before_its_process_is_opened() {
    let creds = PeerCredentials {
        uid: read_effective_uid() ^ 1,
        ..credentials(std::process::id())
    };
    let refusal = identify_peer(&creds, u64::MAX, || {
        panic!("another user's process must not be opened")
    });
    assert!(matches!(refusal, Err(PeerObservationError::WrongUser)));
}

#[test]
fn the_process_id_is_used_only_where_the_kernel_has_no_peer_pidfd() {
    let identify = |errno| {
        identify_peer(&credentials(std::process::id()), 1234, || {
            Err(io::Error::from_raw_os_error(errno))
        })
    };
    let peer = identify(ENOPROTOOPT).unwrap();
    assert_eq!(peer.must_predate, Some(1234));
    assert!(require_pid(&peer.pidfd, std::process::id()).is_ok());
    for errno in [EINVAL, EPERM] {
        assert!(matches!(
            identify(errno),
            Err(PeerObservationError::Observation(error)) if error.raw_os_error() == Some(errno)
        ));
    }
}

#[test]
fn a_process_that_started_after_the_connection_is_not_the_peer() {
    struct Child(std::process::Child);
    impl Drop for Child {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    let connected_at = read_boot_ticks().unwrap();
    let child = Child(
        std::process::Command::new("/bin/sleep")
            .arg("60")
            .env_clear()
            .spawn()
            .unwrap(),
    );
    let started = ProcessStat::read(child.0.id()).unwrap().start_ticks;
    let trust = PeerTrust::for_test("/tmp".into(), "/tmp".into(), Duration::from_secs(60));
    let verify = |connected_at| {
        identify_peer(&credentials(child.0.id()), connected_at, || {
            Err(io::Error::from_raw_os_error(ENOPROTOOPT))
        })
        .unwrap()
        .verify_host(&trust)
        .unwrap_err()
        .to_string()
    };
    let late = "peer process did not start before the connection";
    assert_eq!(verify(connected_at), late);
    assert_eq!(verify(started), late, "the same tick counts as later");
    // An earlier process gets to the next check, which this program fails.
    assert_ne!(verify(started + 1), late);
}

#[test]
fn the_wait_ends_with_the_start_tick_or_when_the_clock_fails() {
    let mut readings = [99, 100, 100, 101].into_iter();
    wait_out_tick(100, || Ok(readings.next().expect("the tick was over")));
    assert_eq!(readings.next(), None, "the wait ended in the start tick");

    let mut reads = 0;
    wait_out_tick(100, || {
        reads += 1;
        Err(io::ErrorKind::Other.into())
    });
    assert_eq!(reads, 1);
    // A clock that stands still: this returns at all.
    let started = Instant::now();
    wait_out_tick(100, || Ok(100));
    assert!(started.elapsed() >= Duration::from_millis(50));

    wait_out_start_tick();
    let own = ProcessStat::read(std::process::id()).unwrap().start_ticks;
    assert!(read_boot_ticks().unwrap() > own);
}

#[test]
fn deleted_exe_link_refuses_even_if_the_original_path_is_allowed() {
    let path = Path::new("/opt/google/chrome/chrome");
    assert!(require_named_image(path).is_ok());
    let deleted = Path::new("/opt/google/chrome/chrome (deleted)");
    let error = require_named_image(deleted).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    assert!(!error.to_string().contains("needs Linux"));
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
    use crate::peer_trailer_v2;
    use crate::test_identities::{install_default_key_list, key, TEST_SIGNER};
    use std::fs;

    let scratch = Scratch::new("parent");
    install_default_key_list(&scratch.0).unwrap();
    let trust = PeerTrust::for_test(
        scratch.0.clone(),
        scratch.0.clone(),
        std::time::Duration::from_secs(60),
    );
    let image_with_trailer = |signer: &str, role: PeerRole| {
        let path = scratch.0.join("image");
        let mut file = File::options()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)
            .unwrap();
        fs::remove_file(path).unwrap();
        peer_trailer_v2::append(&mut file, &key(signer), signer, role, TARGET, "1.0.0").unwrap();
        file
    };

    let pid = std::process::id();
    let mut candidate = ParentProcess {
        pid,
        pidfd: PidFd::open_process(pid).unwrap(),
        start_ticks: 1234,
        image: image_with_trailer(TEST_SIGNER, PeerRole::TestParent),
        path: "/not/a/packaged/browser".into(),
    };
    let result = candidate.attest(&trust, 2000);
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

    candidate.image = image_with_trailer(TEST_SIGNER, PeerRole::Host);
    assert!(candidate.attest(&trust, 2000).is_err());
    candidate.image = image_with_trailer("unlisted", PeerRole::TestParent);
    assert!(candidate.attest(&trust, 2000).is_err());
}

struct Scratch(PathBuf);

impl Scratch {
    fn new(label: &str) -> Self {
        use std::os::unix::fs::DirBuilderExt;
        let path = PathBuf::from(format!("/tmp/ck-linux-{label}-{}", std::process::id()));
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&path)
            .unwrap();
        Self(path)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// An update puts a new file at the install path while the old program still runs.
/// The kernel then marks the old program's path as deleted, and Chrome's next start
/// of the host runs the new file.
#[test]
fn only_the_file_at_the_install_path_may_run() {
    use std::fs;
    let scratch = Scratch::new("place");
    let installed = scratch.0.join("host");
    let old = File::create_new(&installed).unwrap();
    let identity = |file: &File| {
        let metadata = file.metadata().unwrap();
        (metadata.dev(), metadata.ino())
    };
    assert!(require_installed(&installed, &installed, identity(&old)).is_ok());

    // A second name for the same file, in another folder.
    let elsewhere = Scratch::new("elsewhere");
    let copy = elsewhere.0.join("host");
    fs::hard_link(&installed, &copy).unwrap();
    assert!(require_installed(&installed, &copy, identity(&old)).is_err());

    let staged = scratch.0.join("staged");
    let new = File::create_new(&staged).unwrap();
    fs::rename(&staged, &installed).unwrap();
    let mut deleted = installed.clone().into_os_string();
    deleted.push(" (deleted)");
    assert!(require_installed(&installed, Path::new(&deleted), identity(&old)).is_err());
    assert!(require_installed(&installed, &installed, identity(&old)).is_err());
    assert!(require_installed(&installed, &installed, identity(&new)).is_ok());
}
