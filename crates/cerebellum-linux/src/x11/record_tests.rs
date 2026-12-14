use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::thread;
use std::time::Duration;

use x11rb::rust_connection::DefaultStream;
use x11rb::x11_utils::Serialize as _;

use super::super::{bracket_scope, operation_scope, Atoms, Facilities};
use super::*;

const RECORD: u8 = 150;

struct Peer {
    stream: UnixStream,
    sequence: u16,
}

fn wire() -> (Wire, Peer) {
    let (client, mut server) = UnixStream::pair().unwrap();
    server
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let mut setup = xproto::Setup {
        status: 1,
        protocol_major_version: 11,
        resource_id_base: 0x20_0000,
        resource_id_mask: 0x1f_ffff,
        maximum_request_length: u16::MAX,
        roots: vec![xproto::Screen::default()],
        ..Default::default()
    }
    .serialize();
    let length = ((setup.len() - 8) / 4) as u16;
    setup[6..8].copy_from_slice(&length.to_ne_bytes());
    server.write_all(&setup).unwrap();
    let (client, _) = DefaultStream::from_unix_stream(client).unwrap();
    let wire = Wire::connect_to_stream(BoundedStream::from(client), 0).unwrap();
    server.read_exact(&mut [0; 12]).unwrap();
    (
        wire,
        Peer {
            stream: server,
            sequence: 0,
        },
    )
}

fn control(wire: Wire) -> Connection {
    Connection {
        wire,
        source: super::super::WireSource::InMemoryFixture,
        screen: 0,
        atoms: Atoms {
            clients: 0,
            client_list: 0,
            active: 0,
            restack: 0,
            compositor: 0,
        },
        facilities: Facilities {
            composite: false,
            damage: false,
            resource: false,
        },
        shape: false,
        probe_focus: Default::default(),
        pointer_route: Default::default(),
        #[cfg(feature = "x11-test-support")]
        read_count: Default::default(),
        #[cfg(feature = "x11-test-support")]
        before_image_read: Default::default(),
        #[cfg(feature = "x11-test-support")]
        before_key_post: Default::default(),
        #[cfg(feature = "x11-test-support")]
        after_key_post: Default::default(),
        #[cfg(feature = "x11-test-support")]
        after_button_press: Default::default(),
        #[cfg(feature = "x11-test-support")]
        button_probe: Default::default(),
    }
}

impl Peer {
    fn request(&mut self, major: u8) -> (u8, Vec<u8>) {
        let mut header = [0; 4];
        self.stream.read_exact(&mut header).unwrap();
        assert_eq!(header[0], major);
        self.sequence += 1;
        let words = u16::from_ne_bytes([header[2], header[3]]);
        let mut body = vec![0; usize::from(words) * 4 - 4];
        self.stream.read_exact(&mut body).unwrap();
        (header[1], body)
    }

    fn record_extension(&mut self) {
        self.request(xproto::QUERY_EXTENSION_REQUEST);
        let reply = xproto::QueryExtensionReply {
            sequence: self.sequence,
            present: true,
            major_opcode: RECORD,
            ..Default::default()
        }
        .serialize();
        self.reply(&reply).unwrap();
    }

    fn context(&mut self, opcode: u8) -> u32 {
        let (minor, body) = self.request(RECORD);
        assert_eq!(minor, opcode);
        u32::from_ne_bytes(body[..4].try_into().unwrap())
    }

    fn sync_request(&mut self) -> u16 {
        self.request(xproto::GET_INPUT_FOCUS_REQUEST);
        self.sequence
    }

    fn sync_reply(&mut self, sequence: u16) -> io::Result<()> {
        let reply = xproto::GetInputFocusReply {
            sequence,
            ..Default::default()
        }
        .serialize();
        self.reply(&reply)
    }

    fn reply(&mut self, header: &[u8]) -> io::Result<()> {
        let mut packet = [0; 32];
        packet[..header.len()].copy_from_slice(header);
        self.stream.write_all(&packet)
    }

    fn sync(&mut self) {
        let sequence = self.sync_request();
        self.sync_reply(sequence).unwrap();
    }

    fn record_error(&mut self, opcode: u8) {
        let mut packet = [0; 32];
        packet[1] = xproto::VALUE_ERROR;
        packet[2..4].copy_from_slice(&self.sequence.to_ne_bytes());
        packet[8..10].copy_from_slice(&u16::from(opcode).to_ne_bytes());
        packet[10] = RECORD;
        self.stream.write_all(&packet).unwrap();
    }

    fn expect_closed(&mut self) {
        match self.stream.read(&mut [0; 1]) {
            Ok(0) => (),
            Err(error) if error.kind() == io::ErrorKind::ConnectionReset => (),
            other => panic!("expected the client to close the connection, got {other:?}"),
        }
    }
}

#[test]
fn expired_front_query_preserves_restore_request_sequence() {
    for query in [Connection::active_window, Connection::input_focus] {
        let (control_wire, mut peer) = wire();
        let control = control(control_wire);
        {
            let _front = bracket_scope(std::time::Instant::now());
            assert_eq!(query(&control), Err(Error::Connection));
        }

        let server = thread::spawn(move || {
            peer.sync();
            peer
        });
        let _restore = bracket_scope(std::time::Instant::now() + Duration::from_secs(1));
        let reply = control.input_focus();
        let _peer = server.join().unwrap();
        assert_eq!(reply, Ok(None), "restore must receive the first wire reply");
    }
}

#[test]
fn deadline_operation_tolerates_a_stall_that_a_grab_does_not() {
    for grabbing in [false, true] {
        let (control_wire, mut peer) = wire();
        let control = control(control_wire);
        let server = thread::spawn(move || {
            let sequence = peer.sync_request();
            thread::sleep(Duration::from_millis(300));
            peer.sync_reply(sequence).unwrap();
            peer
        });
        let _operation = operation_scope();
        let _grab = grabbing.then(|| control.grab_scope());
        let reply = control.input_focus();
        let _peer = server.join().unwrap();
        assert_eq!(
            reply,
            if grabbing {
                Err(Error::Connection)
            } else {
                Ok(None)
            }
        );
    }
}

#[test]
fn deadline_operation_is_shared_across_requests() {
    let (control_wire, mut peer) = wire();
    let control = control(control_wire);
    let server = thread::spawn(move || {
        for _ in 0..4 {
            let sequence = peer.sync_request();
            thread::sleep(Duration::from_millis(300));
            peer.sync_reply(sequence).unwrap();
        }
        peer
    });
    let started = std::time::Instant::now();
    let _operation = operation_scope();
    for _ in 0..3 {
        assert_eq!(control.input_focus(), Ok(None));
    }
    assert_eq!(control.input_focus(), Err(Error::Connection));
    assert!(started.elapsed() >= Duration::from_millis(950));
    let _peer = server.join().unwrap();
}

#[test]
fn deadline_bracket_only_allows_the_remaining_time() {
    let (control_wire, mut peer) = wire();
    let control = control(control_wire);
    let server = thread::spawn(move || {
        let sequence = peer.sync_request();
        thread::sleep(Duration::from_millis(45));
        peer.sync_reply(sequence).unwrap();
        peer
    });
    let _operation = operation_scope();
    let _bracket = bracket_scope(std::time::Instant::now() + Duration::from_millis(20));
    let reply = control.input_focus();
    let _peer = server.join().unwrap();
    assert_eq!(reply, Err(Error::Connection));
}

#[test]
fn deadline_drops_grab_without_losing_operation_scope() {
    let (control_wire, mut peer) = wire();
    let control = control(control_wire);
    let server = thread::spawn(move || {
        let sequence = peer.sync_request();
        thread::sleep(Duration::from_millis(300));
        peer.sync_reply(sequence).unwrap();
        peer
    });
    let _operation = operation_scope();
    drop(control.grab_scope());
    let reply = control.input_focus();
    let _peer = server.join().unwrap();
    assert_eq!(reply, Ok(None));
}

#[test]
fn stalled_keyboard_read_leaves_the_wire_available_for_checked_ungrab() {
    let (control_wire, mut peer) = wire();
    let control = control(control_wire);
    let server = thread::spawn(move || {
        peer.request(xproto::GRAB_SERVER_REQUEST);
        peer.sync();
        // The reply to this query never arrives. The cleanup round trip can
        // still confirm that the server processed UngrabServer.
        peer.sync_request();
        peer.request(xproto::UNGRAB_SERVER_REQUEST);
        peer.sync();
        peer.sync();
        peer
    });
    let _operation = operation_scope();
    let grab = control.grab_keyboard_server().unwrap();
    {
        let _short = bracket_scope(std::time::Instant::now() + Duration::from_millis(20));
        assert!(matches!(
            control.drain_input_with_deadline(),
            Err(super::super::InputDrainError::SyncDeadline)
        ));
    }
    assert_eq!(grab.finish(), Ok(()));
    assert!(!control.is_disconnected());
    assert!(control.drain_input_with_deadline().unwrap().is_empty());
    let _peer = server.join().unwrap();
}

#[test]
fn stalled_keyboard_grab_confirmation_is_checked_for_cleanup() {
    let (control_wire, mut peer) = wire();
    let control = control(control_wire);
    let server = thread::spawn(move || {
        peer.request(xproto::GRAB_SERVER_REQUEST);
        peer.sync_request();
        peer.request(xproto::UNGRAB_SERVER_REQUEST);
        peer.sync();
        peer.sync();
        peer
    });
    let _operation = operation_scope();
    assert!(matches!(
        control.grab_keyboard_server(),
        Err(Error::Connection)
    ));
    assert!(!control.is_disconnected());
    assert_eq!(control.input_focus(), Ok(None));
    let _peer = server.join().unwrap();
}

#[test]
fn lost_keyboard_ungrab_confirmation_retires_the_wire() {
    let (control_wire, mut peer) = wire();
    let control = control(control_wire);
    let server = thread::spawn(move || {
        peer.request(xproto::GRAB_SERVER_REQUEST);
        peer.sync();
        peer.request(xproto::UNGRAB_SERVER_REQUEST);
        peer.sync_request();
        peer.expect_closed();
    });
    let _operation = operation_scope();
    assert_eq!(
        control.grab_keyboard_server().unwrap().finish(),
        Err(Error::Connection)
    );
    assert!(control.is_disconnected());
    server.join().unwrap();
}

#[test]
fn deadline_stalled_release_catcher_ungrabs_or_disconnects() {
    for confirm in [true, false] {
        let (control_wire, mut peer) = wire();
        let control = control(control_wire);
        let server = thread::spawn(move || {
            peer.request(xproto::GRAB_SERVER_REQUEST);
            peer.sync();
            peer.request(xproto::GET_GEOMETRY_REQUEST);
            // Withhold the geometry reply until UngrabServer arrives.
            peer.request(xproto::UNGRAB_SERVER_REQUEST);
            let sync = peer.sync_request();
            if confirm {
                peer.sync_reply(sync).unwrap();
            } else {
                peer.expect_closed();
            }
            peer
        });
        let _operation = operation_scope();
        let grab = control.grab_server().unwrap();
        let started = std::time::Instant::now();
        assert_eq!(grab.release_window().err(), Some(Error::Connection));
        assert!(started.elapsed() < Duration::from_millis(300));
        drop(grab);
        let _peer = server.join().unwrap();
        assert_eq!(control.is_disconnected(), !confirm);
    }
}

#[test]
fn stalled_create_confirmation_still_frees_the_context() {
    let (control_wire, mut peer) = wire();
    let control = control(control_wire);
    let (data, _unused) = wire();
    let recorder = ButtonRecorder {
        wire: data,
        xinput: None,
    };
    let server = thread::spawn(move || {
        peer.record_extension();
        let id = peer.context(record::CREATE_CONTEXT_REQUEST);
        let stalled = peer.sync_request();
        // Hold the first confirmation until the client times out and sends FreeContext.
        assert_eq!(peer.context(record::FREE_CONTEXT_REQUEST), id);
        peer.sync_reply(stalled).unwrap();
        peer.sync();
        peer
    });

    assert_eq!(recorder.start(&control).err(), Some(Error::Connection));
    let _peer = server.join().unwrap();
    assert!(!control.is_disconnected());
}

#[test]
fn failed_enable_reply_frees_context_and_keeps_control_usable() {
    let (control_wire, mut peer) = wire();
    let control = control(control_wire);
    let (data, mut data_peer) = wire();
    let recorder = ButtonRecorder {
        wire: data,
        xinput: None,
    };
    let server = thread::spawn(move || {
        peer.record_extension();
        let id = peer.context(record::CREATE_CONTEXT_REQUEST);
        peer.sync();
        data_peer.record_extension();
        assert_eq!(data_peer.context(record::ENABLE_CONTEXT_REQUEST), id);
        data_peer.record_error(record::ENABLE_CONTEXT_REQUEST);
        assert_eq!(peer.context(record::FREE_CONTEXT_REQUEST), id);
        peer.sync();
        peer.sync();
        peer
    });

    assert_eq!(recorder.start(&control).err(), Some(Error::Unreadable));
    assert!(!control.is_disconnected());
    xproto::get_input_focus(&control.wire)
        .unwrap()
        .reply()
        .unwrap();
    let _peer = server.join().unwrap();
}

#[test]
fn failed_final_free_retires_control() {
    let (control_wire, mut peer) = wire();
    let control = control(control_wire);
    let (data, mut data_peer) = wire();
    let recorder = ButtonRecorder {
        wire: data,
        xinput: None,
    };
    let server = thread::spawn(move || {
        peer.record_extension();
        let id = peer.context(record::CREATE_CONTEXT_REQUEST);
        peer.sync();
        data_peer.record_extension();
        assert_eq!(data_peer.context(record::ENABLE_CONTEXT_REQUEST), id);
        let start = record::EnableContextReply {
            sequence: data_peer.sequence,
            category: START_OF_DATA,
            ..Default::default()
        };
        data_peer.stream.write_all(&start.serialize()).unwrap();
        assert_eq!(peer.context(record::FREE_CONTEXT_REQUEST), id);
        peer.record_error(record::FREE_CONTEXT_REQUEST);
        let sequence = peer.sync_request();
        // The FreeContext error lets the client retire the connection before the sync reply.
        if let Err(error) = peer.sync_reply(sequence) {
            assert!(
                matches!(
                    error.kind(),
                    io::ErrorKind::BrokenPipe | io::ErrorKind::ConnectionReset
                ),
                "failed to write the final sync reply: {error}"
            );
        }
        peer.expect_closed();
    });

    drop(recorder.start(&control).unwrap());
    assert!(control.is_disconnected());
    server.join().unwrap();
}
