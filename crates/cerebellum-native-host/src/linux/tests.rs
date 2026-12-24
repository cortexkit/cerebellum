use super::*;
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};

struct Scratch(PathBuf);

impl Scratch {
    fn new(label: &str) -> Self {
        let root = PathBuf::from(format!("/tmp/cknh-{label}-{}", std::process::id()));
        cerebellum_core::private_fs::create_dir(&root).unwrap();
        Self(root)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn endpoint_requires_the_expected_owner_and_exact_modes() {
    let scratch = Scratch::new("meta");
    let root = &scratch.0;
    let endpoint = root.join("socket");
    let _listener = UnixListener::bind(&endpoint).unwrap();
    fs::set_permissions(&endpoint, fs::Permissions::from_mode(0o600)).unwrap();
    let owner = fs::symlink_metadata(root).unwrap().uid();
    assert!(check_endpoint(&endpoint, owner).is_ok());
    assert_eq!(
        check_endpoint(&endpoint, owner ^ 1).unwrap_err().kind(),
        io::ErrorKind::PermissionDenied
    );
    let socket = fs::symlink_metadata(&endpoint).unwrap();
    assert!(owned_with_mode(&socket, owner, 0o600));
    assert!(!owned_with_mode(&socket, owner ^ 1, 0o600));

    for (path, mode) in [(root, 0o755), (&endpoint, 0o660)] {
        let permissions = fs::symlink_metadata(path).unwrap().permissions();
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
        assert_eq!(
            check_endpoint(&endpoint, owner).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        fs::set_permissions(path, permissions).unwrap();
    }
}

#[test]
fn full_linux_socket_backlog_refuses_without_waiting() {
    let scratch = Scratch::new("busy");
    let endpoint = scratch.0.join("socket");
    let listener = UnixListener::bind(&endpoint).unwrap();
    // SAFETY: listener is a live AF_UNIX listening descriptor. Linux permits
    // one queued connection for a zero backlog, so the second will not fit.
    assert_eq!(unsafe { libc::listen(listener.as_raw_fd(), 0) }, 0);
    let _queued = UnixStream::connect(&endpoint).unwrap();

    let pending = connect::PendingConnection::new(&endpoint).unwrap();
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let _ = tx.send(pending.open(read_boot_ticks));
    });
    let error = rx
        .recv_timeout(Duration::from_millis(500))
        .expect("connect waited for space in the server's backlog")
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
    assert!(error.to_string().contains("cerebellum socket is busy"));

    let _accepted = listener.accept().unwrap();
    let (connected, _) = connect::PendingConnection::new(&endpoint)
        .unwrap()
        .open(read_boot_ticks)
        .unwrap();
    // SAFETY: connected is live and F_GETFL reads its flags without an argument.
    let flags = unsafe { libc::fcntl(connected.as_raw_fd(), libc::F_GETFL) };
    assert!(flags >= 0);
    assert_eq!(flags & libc::O_NONBLOCK, 0, "handshake needs blocking I/O");
}

#[test]
fn the_clock_is_read_before_the_server_sees_a_connection() {
    let scratch = Scratch::new("clock");
    let endpoint = scratch.0.join("socket");
    let listener = UnixListener::bind(&endpoint).unwrap();
    listener.set_nonblocking(true).unwrap();
    let (_socket, connected_at) = connect::PendingConnection::new(&endpoint)
        .unwrap()
        .open(|| {
            assert_eq!(
                listener.accept().unwrap_err().kind(),
                io::ErrorKind::WouldBlock,
                "the host connected before it read the clock"
            );
            Ok(1234)
        })
        .unwrap();
    assert_eq!(connected_at, 1234);
    assert!(listener.accept().is_ok());
}

#[test]
fn the_server_check_gets_the_time_of_the_connection() {
    let (socket, _server) = UnixStream::pair().unwrap();
    let parent = cerebellum_bridge_protocol::ParentAttestation {
        team_id: Some("EQHXZ8M8AV".into()),
        probe_cdhash: None,
        pid: 12,
        start_time_micros: 34,
    };
    let checked = Cell::new(None);
    let refused = establish_timed_session(
        "origin".into(),
        parent.into(),
        || Ok((socket, 1234)),
        |_, connected_at| {
            checked.set(Some(connected_at));
            Err(io::ErrorKind::PermissionDenied.into())
        },
    );
    assert!(refused.is_err());
    assert_eq!(checked.get(), Some(1234));
}

/// The host exits when it stops waiting for the check, and only the check stops an
/// rpm that hangs.
#[test]
fn a_hung_rpm_is_stopped_before_the_host_stops_waiting() {
    use cerebellum_bridge_protocol::linux::PACKAGE_CHECK_LIMIT;
    assert!(PACKAGE_CHECK_LIMIT + Duration::from_millis(200) <= CHECK_TIMEOUT);
}

/// The relay is idle: only the recheck of the key list can end it.
#[cfg(feature = "bridge-test-identities")]
#[test]
fn a_withdrawn_server_key_ends_the_idle_relay() {
    use cerebellum_bridge_protocol::peer_trailer_v2::{append, PeerRole};
    use cerebellum_bridge_protocol::test_identities::{
        install_key_list, key, KeyState, TEST_SIGNER,
    };
    use std::io::{Cursor, Read};

    const TARGET: &str = "any target";
    let scratch = Scratch::new("withdrawn");
    let data = scratch.0.join("data");
    install_key_list(&data, 1, &[(TEST_SIGNER, KeyState::Active)]).unwrap();
    let mut image = Cursor::new(b"image".to_vec());
    let role = PeerRole::Cerebellum;
    append(
        &mut image,
        &key(TEST_SIGNER),
        TEST_SIGNER,
        role,
        TARGET,
        "1",
    )
    .unwrap();
    let interval = Duration::from_millis(50);
    let trust = PeerTrust::for_test(data.clone(), scratch.0.clone(), interval);
    let server = trust.verify(&mut image, role, TARGET).unwrap();

    let (host, mut daemon) = UnixStream::pair().unwrap();
    let (chrome, _chrome_keeps_open) = UnixStream::pair().unwrap();
    crate::close_when_withdrawn(&server, &host).unwrap();
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let _ = tx.send(relay(host, 1, chrome, &mut io::sink()).into_result());
    });
    assert!(rx.recv_timeout(Duration::from_millis(300)).is_err());

    install_key_list(&data, 2, &[(TEST_SIGNER, KeyState::Compromised)]).unwrap();
    // The host ends like after a closed connection, and the daemon sees the end.
    rx.recv_timeout(Duration::from_secs(5))
        .expect("the relay outlived the withdrawn key")
        .unwrap();
    daemon
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    assert_eq!(daemon.read(&mut [0]).unwrap(), 0);
}
