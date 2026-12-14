//! Release recordings and a racing tooltip on a private Xvfb display.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use x11rb::connection::Connection as _;
use x11rb::protocol::xinput::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{self as x, ConnectionExt as _};
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;

use super::Connection;

/// Assign the fixture client its own master pointer on a private X server.
pub fn second_pointer(connection: &Connection) -> u16 {
    let wire = &connection.wire;
    wire.xinput_xi_query_version(2, 0).unwrap().reply().unwrap();
    wire.xinput_xi_change_hierarchy(&[xinput::HierarchyChange {
        len: 3,
        data: xinput::HierarchyChangeData::AddMaster(xinput::HierarchyChangeDataAddMaster {
            send_core: true,
            enable: true,
            name: b"Test".to_vec(),
        }),
    }])
    .unwrap()
    .check()
    .unwrap();
    let master = wire
        .xinput_xi_query_device(xinput::Device::ALL_MASTER)
        .unwrap()
        .reply()
        .unwrap()
        .infos
        .into_iter()
        .find(|info| info.name == b"Test pointer")
        .unwrap()
        .deviceid;
    wire.xinput_xi_set_client_pointer(x11rb::NONE, master)
        .unwrap()
        .check()
        .unwrap();
    master
}

/// Remove a master pointer and its keyboard, floating their slaves. X
/// clears the ClientPointer of every client that was using that master.
pub fn remove_master(connection: &Connection, master: u16) {
    connection
        .wire
        .xinput_xi_change_hierarchy(&[xinput::HierarchyChange {
            len: 3,
            data: xinput::HierarchyChangeData::RemoveMaster(
                xinput::HierarchyChangeDataRemoveMaster {
                    deviceid: master,
                    return_mode: xinput::ChangeMode::FLOAT,
                    return_pointer: 0,
                    return_keyboard: 0,
                },
            ),
        }])
        .unwrap()
        .check()
        .unwrap();
}

/// A window owned by the client whose pointer the fixture will change.
pub fn client_pointer_anchor(connection: &Connection) -> u32 {
    let wire = &connection.wire;
    let window = wire.generate_id().unwrap();
    wire.create_window(
        0,
        window,
        connection.root(),
        0,
        0,
        1,
        1,
        0,
        x::WindowClass::INPUT_ONLY,
        x11rb::COPY_FROM_PARENT,
        &x::CreateWindowAux::new(),
    )
    .unwrap()
    .check()
    .unwrap();
    window
}

pub fn set_client_pointer(connection: &Connection, window: u32, master: u16) {
    connection
        .wire
        .xinput_xi_set_client_pointer(window, master)
        .unwrap()
        .check()
        .unwrap();
}

pub fn client_pointer(connection: &Connection, window: u32) -> Option<u16> {
    let reply = connection
        .wire
        .xinput_xi_get_client_pointer(window)
        .unwrap()
        .reply()
        .unwrap();
    reply.set.then_some(reply.deviceid)
}

type Hook = Box<dyn FnOnce() + Send>;
type MapHook = Box<dyn FnOnce(&Connection) + Send>;

#[derive(Default)]
pub(in crate::x11) struct Probe {
    pub(in crate::x11) after_grab: Option<Hook>,
    pub(in crate::x11) after_map: Option<MapHook>,
    pub(in crate::x11) before_release: Option<MapHook>,
    pub(in crate::x11) release_fault: Option<ReleaseFault>,
    pub(in crate::x11) abandoned_releases: usize,
    pub(in crate::x11) fail_catcher: bool,
    pub(in crate::x11) before_keyboard_grab: Option<Hook>,
    pub(in crate::x11) before_keyboard_state_request: Option<Hook>,
    pub(in crate::x11) before_observer_sync: Option<Hook>,
    pub(in crate::x11) before_key_write: Option<Hook>,
    pub(in crate::x11) after_keyboard_grab: Option<Hook>,
    pub(in crate::x11) after_keyboard_ungrab: Option<Hook>,
    pub(in crate::x11) fail_keyboard_ungrab_sync: bool,
    pub(in crate::x11) fail_keyboard_passive_probe: bool,
    #[cfg(debug_assertions)]
    pub(in crate::x11) omit_record: bool,
    sample: Option<Sample>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::x11) enum ReleaseFault {
    Withhold,
    LoseReply,
}

pub fn withhold_next_release(connection: &Connection) {
    connection.button_probe.lock().unwrap().release_fault = Some(ReleaseFault::Withhold);
}

pub fn lose_next_release_reply(connection: &Connection) {
    connection.button_probe.lock().unwrap().release_fault = Some(ReleaseFault::LoseReply);
}

#[derive(Default)]
pub struct Sample {
    pub grabs: Vec<Duration>,
    pub releases: Vec<(&'static str, u32, u32)>,
    windows: HashSet<u32>,
}

impl Probe {
    pub(in crate::x11) fn watch_window(&mut self, window: u32) {
        if let Some(sample) = &mut self.sample {
            sample.windows.insert(window);
        }
    }

    pub(in crate::x11) fn record_duration(&mut self, duration: Duration) {
        if let Some(sample) = &mut self.sample {
            sample.grabs.push(duration);
        }
    }

    pub(in crate::x11) fn observe(&mut self, event: &Event) {
        if let Some(sample) = &mut self.sample {
            if let Some((protocol, window, button)) = release_event(event) {
                if sample.windows.contains(&window) {
                    sample.releases.push((protocol, window, button));
                }
            }
        }
    }
}

pub fn start_recording(connection: &Connection) {
    connection.button_probe.lock().unwrap().sample = Some(Sample::default());
}

pub fn finish_recording(connection: &Connection) -> Sample {
    connection
        .button_probe
        .lock()
        .unwrap()
        .sample
        .take()
        .unwrap()
}

pub fn after_next_server_grab(connection: &Connection, hook: impl FnOnce() + Send + 'static) {
    assert!(connection
        .button_probe
        .lock()
        .unwrap()
        .after_grab
        .replace(Box::new(hook))
        .is_none());
}

pub fn after_next_release_window_map(
    connection: &Connection,
    hook: impl FnOnce(&Connection) + Send + 'static,
) {
    assert!(connection
        .button_probe
        .lock()
        .unwrap()
        .after_map
        .replace(Box::new(hook))
        .is_none());
}

pub fn before_next_button_release(
    connection: &Connection,
    hook: impl FnOnce(&Connection) + Send + 'static,
) {
    assert!(connection
        .button_probe
        .lock()
        .unwrap()
        .before_release
        .replace(Box::new(hook))
        .is_none());
}

pub fn fail_next_catcher(connection: &Connection) {
    connection.button_probe.lock().unwrap().fail_catcher = true;
}

pub fn move_during_next_release(connection: &Connection, point: (i16, i16)) {
    before_next_button_release(connection, move |x| x.fake_pointer_motion(point).unwrap());
}

#[cfg(debug_assertions)]
pub fn omit_record_extension(connection: &Connection) {
    connection.button_probe.lock().unwrap().omit_record = true;
}

pub(super) fn release_event(event: &Event) -> Option<(&'static str, u32, u32)> {
    match event {
        Event::ButtonRelease(e) => Some(("core", e.event, e.detail.into())),
        Event::XinputButtonRelease(e) => Some(("XI2", e.event, e.detail)),
        _ => None,
    }
}

pub(super) fn grab_ancestor_button(client: &RustConnection, ancestor: u32) {
    client
        .grab_button(
            false,
            ancestor,
            x::EventMask::BUTTON_PRESS | x::EventMask::BUTTON_RELEASE,
            x::GrabMode::ASYNC,
            x::GrabMode::ASYNC,
            x11rb::NONE,
            x11rb::NONE,
            x::ButtonIndex::M1,
            x::ModMask::default(),
        )
        .unwrap()
        .check()
        .unwrap();
}

pub struct Tooltip {
    client: RustConnection,
    pub window: u32,
}

impl Tooltip {
    pub fn grab_pointer(&self) {
        let reply = self
            .client
            .grab_pointer(
                false,
                self.window,
                x::EventMask::BUTTON_RELEASE,
                x::GrabMode::ASYNC,
                x::GrabMode::ASYNC,
                x11rb::NONE,
                x11rb::NONE,
                x11rb::CURRENT_TIME,
            )
            .unwrap()
            .reply()
            .unwrap();
        assert_eq!(reply.status, x::GrabStatus::SUCCESS);
    }

    pub fn ungrab_pointer(&self) {
        self.client
            .ungrab_pointer(x11rb::CURRENT_TIME)
            .unwrap()
            .check()
            .unwrap();
    }

    pub fn grab_ancestor_button(&self, ancestor: u32) {
        grab_ancestor_button(&self.client, ancestor);
    }

    pub fn map_during_next_release(&self, posting: &Connection) {
        let window = self.window;
        // Only the posting connection can map the window under its server grab.
        before_next_button_release(posting, move |x| {
            x.wire.map_window(window).unwrap().check().unwrap();
        });
    }

    pub fn open(display: &str, point: (i16, i16)) -> Self {
        let (client, screen) = x11rb::connect(Some(display)).unwrap();
        let window = client.generate_id().unwrap();
        client
            .create_window(
                0,
                window,
                client.setup().roots[screen].root,
                point.0,
                point.1,
                12,
                12,
                0,
                x::WindowClass::INPUT_OUTPUT,
                x11rb::COPY_FROM_PARENT,
                &x::CreateWindowAux::new()
                    .override_redirect(1)
                    .event_mask(x::EventMask::BUTTON_PRESS | x::EventMask::BUTTON_RELEASE),
            )
            .unwrap()
            .check()
            .unwrap();
        client
            .xinput_xi_query_version(2, 1)
            .unwrap()
            .reply()
            .unwrap();
        client
            .xinput_xi_select_events(
                window,
                &[xinput::EventMask {
                    deviceid: u16::from(xinput::Device::ALL_MASTER),
                    mask: vec![
                        xinput::XIEventMask::BUTTON_PRESS | xinput::XIEventMask::BUTTON_RELEASE,
                    ],
                }],
            )
            .unwrap()
            .check()
            .unwrap();
        Self { client, window }
    }

    pub fn queue_map(&self) {
        self.client.map_window(self.window).unwrap().ignore_error();
        // Do not wait: the server cannot process this request until UngrabServer.
        self.client.flush().unwrap();
    }

    pub fn buttons(&self) -> Vec<(&'static str, u32, u32)> {
        self.client.get_input_focus().unwrap().reply().unwrap();
        std::iter::from_fn(|| self.client.poll_for_event().unwrap())
            .filter_map(|event| match event {
                Event::ButtonPress(e) => Some(("core press", e.event, e.detail.into())),
                Event::XinputButtonPress(e) => Some(("XI2 press", e.event, e.detail)),
                _ => release_event(&event),
            })
            .collect()
    }
}

// Core `AllowEvents` modes a [`SyncGrabOwner`] script can send.
pub const ASYNC_POINTER: u8 = 0;
pub const SYNC_POINTER: u8 = 1;
pub const REPLAY_POINTER: u8 = 2;

/// A client holding a synchronous passive button-1 grab on a window, as a
/// window manager does for click-to-focus. The first press on the window
/// freezes the pointer and is delivered to this client. It then sends the
/// scripted core `AllowEvents` requests, each at its delay after the press
/// arrived. Dropping it closes its connection, which ends any grab left.
pub struct SyncGrabOwner {
    done: Arc<std::sync::atomic::AtomicBool>,
    thread: Option<std::thread::JoinHandle<Vec<Duration>>>,
}

impl SyncGrabOwner {
    pub fn open(display: &str, window: u32, script: Vec<(Duration, u8)>) -> Self {
        let (client, _) = x11rb::connect(Some(display)).unwrap();
        client
            .grab_button(
                false,
                window,
                x::EventMask::BUTTON_PRESS | x::EventMask::BUTTON_RELEASE,
                x::GrabMode::SYNC,
                x::GrabMode::ASYNC,
                x11rb::NONE,
                x11rb::NONE,
                x::ButtonIndex::M1,
                x::ModMask::ANY,
            )
            .unwrap()
            .check()
            .unwrap();
        let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let finished = done.clone();
        let thread = std::thread::spawn(move || {
            use std::sync::atomic::Ordering;
            let until = std::time::Instant::now() + Duration::from_secs(5);
            let pressed = loop {
                if finished.load(Ordering::Acquire) || std::time::Instant::now() >= until {
                    return Vec::new();
                }
                match client.poll_for_event().unwrap() {
                    Some(Event::ButtonPress(_)) => break std::time::Instant::now(),
                    Some(_) => {}
                    None => std::thread::sleep(Duration::from_micros(200)),
                }
            };
            let mut sent = Vec::new();
            for (delay, mode) in script {
                std::thread::sleep(
                    (pressed + delay).saturating_duration_since(std::time::Instant::now()),
                );
                client
                    .allow_events(x::Allow::from(mode), x11rb::CURRENT_TIME)
                    .unwrap()
                    .check()
                    .unwrap();
                sent.push(pressed.elapsed());
            }
            sent
        });
        Self {
            done,
            thread: Some(thread),
        }
    }

    /// Wait for the script to finish; when each request went out, measured
    /// from the press's arrival. Empty if no press arrived.
    pub fn finish(mut self) -> Vec<Duration> {
        self.thread.take().unwrap().join().unwrap()
    }
}

impl Drop for SyncGrabOwner {
    fn drop(&mut self) {
        self.done.store(true, std::sync::atomic::Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
