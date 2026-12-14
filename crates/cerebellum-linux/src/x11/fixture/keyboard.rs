//! Reparenting EWMH keyboard fixture on an isolated display.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use x11rb::connection::Connection as _;
use x11rb::protocol::xinput::{self, ConnectionExt as _};
use x11rb::protocol::xkb::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{self as x, ConnectionExt as _};
use x11rb::protocol::xtest::ConnectionExt as _;
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

use super::Connection;

pub fn after_next_key_post(connection: &Connection, action: impl FnOnce() + Send + 'static) {
    after_next_key_post_on_wire(connection, move |_| action());
}

pub(in crate::x11) type KeyPostHook = Box<dyn FnOnce(&Connection) + Send>;

/// Run `action` inside the next key post, after the poster holds its input
/// observer and before the final pre-send check runs.
pub fn before_next_key_post(connection: &Connection, action: impl FnOnce() + Send + 'static) {
    assert!(connection
        .before_key_post
        .lock()
        .unwrap()
        .replace(Box::new(move |_: &Connection| action()))
        .is_none());
}

pub fn after_next_key_post_on_wire(
    connection: &Connection,
    action: impl FnOnce(&Connection) + Send + 'static,
) {
    assert!(connection
        .after_key_post
        .lock()
        .unwrap()
        .replace(Box::new(action))
        .is_none());
}

pub fn before_next_server_grab(connection: &Connection, action: impl FnOnce() + Send + 'static) {
    assert!(connection
        .button_probe
        .lock()
        .unwrap()
        .before_keyboard_grab
        .replace(Box::new(action))
        .is_none());
}

pub fn after_next_server_grab(connection: &Connection, action: impl FnOnce() + Send + 'static) {
    assert!(connection
        .button_probe
        .lock()
        .unwrap()
        .after_keyboard_grab
        .replace(Box::new(action))
        .is_none());
}

pub fn before_next_keyboard_state_request(
    connection: &Connection,
    action: impl FnOnce() + Send + 'static,
) {
    assert!(connection
        .button_probe
        .lock()
        .unwrap()
        .before_keyboard_state_request
        .replace(Box::new(action))
        .is_none());
}

/// Run `action` inside the next key post after its last check passed and
/// before the XTEST request is written.
pub fn before_next_key_write(connection: &Connection, action: impl FnOnce() + Send + 'static) {
    assert!(connection
        .button_probe
        .lock()
        .unwrap()
        .before_key_write
        .replace(Box::new(action))
        .is_none());
}

pub fn before_next_observer_sync(connection: &Connection, action: impl FnOnce() + Send + 'static) {
    assert!(connection
        .button_probe
        .lock()
        .unwrap()
        .before_observer_sync
        .replace(Box::new(action))
        .is_none());
}

pub fn after_next_server_ungrab(connection: &Connection, action: impl FnOnce() + Send + 'static) {
    assert!(connection
        .button_probe
        .lock()
        .unwrap()
        .after_keyboard_ungrab
        .replace(Box::new(action))
        .is_none());
}

pub fn expire_read_wait_in_grab(connection: &Connection) {
    use x11rb::rust_connection::{PollMode, Stream as _};

    let stream = connection.wire.stream();
    assert_ne!(
        stream.1.load(Ordering::Acquire) & super::super::KEYBOARD_GRAB,
        0
    );
    let _expired = super::super::bracket_scope(Instant::now());
    let error = stream.poll(PollMode::Readable).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::TimedOut);
}

pub fn fail_next_ungrab_sync(connection: &Connection) {
    connection
        .button_probe
        .lock()
        .unwrap()
        .fail_keyboard_ungrab_sync = true;
}

/// Inject an ambient input or map change while the posting wire holds the
/// server; requests on a fixture peer would wait until after the grab.
pub fn device_key_on_wire(connection: &Connection, keyboard: u16, key: u8, down: bool) {
    device_key(&connection.wire, keyboard, key, down);
}

pub fn warp_pointer_on_wire(connection: &Connection, window: u32) {
    warp_pointer(&connection.wire, window);
}

/// Move X input focus on the posting wire while it holds the server.
pub fn focus_on_wire(connection: &Connection, window: u32) {
    connection
        .wire
        .set_input_focus(x::InputFocus::PARENT, window, x11rb::CURRENT_TIME)
        .unwrap()
        .check()
        .unwrap();
}

pub fn window_event_selection(connection: &Connection, window: u32) -> (bool, bool) {
    let mask = connection
        .wire
        .get_window_attributes(window)
        .unwrap()
        .reply()
        .unwrap()
        .your_event_mask;
    (
        mask.contains(x::EventMask::STRUCTURE_NOTIFY),
        mask.contains(x::EventMask::FOCUS_CHANGE),
    )
}

pub fn fail_next_passive_keyboard_probe(connection: &Connection) {
    connection
        .button_probe
        .lock()
        .unwrap()
        .fail_keyboard_passive_probe = true;
}

fn warp_pointer(wire: &impl x11rb::connection::Connection, window: u32) {
    wire.warp_pointer(x11rb::NONE, window, 0, 0, 0, 0, 3, 3)
        .unwrap()
        .check()
        .unwrap();
}

pub fn replace_keysym_on_wire(connection: &Connection, code: u8, replacement: u8) {
    connection
        .wire
        .change_keyboard_mapping(
            1,
            code,
            2,
            &[
                u32::from(replacement),
                u32::from(replacement.to_ascii_uppercase()),
            ],
        )
        .unwrap()
        .check()
        .unwrap();
}

fn device_key(wire: &impl x11rb::connection::Connection, keyboard: u16, key: u8, down: bool) {
    let xi = wire
        .extension_information(xinput::X11_EXTENSION_NAME)
        .unwrap()
        .unwrap();
    let event = if down {
        xinput::DEVICE_KEY_PRESS_EVENT
    } else {
        xinput::DEVICE_KEY_RELEASE_EVENT
    };
    // The core event form ignores deviceid and always uses the XTEST slave.
    wire.xtest_fake_input(
        xi.first_event + event,
        key,
        0,
        0,
        0,
        0,
        u8::try_from(keyboard).unwrap(),
    )
    .unwrap()
    .check()
    .unwrap();
}

pub fn after_next_button_press(connection: &Connection, action: impl FnOnce() + Send + 'static) {
    assert!(connection
        .after_button_press
        .lock()
        .unwrap()
        .replace(Box::new(action))
        .is_none());
}

pub fn disconnect_observer(observer: &Connection, peer: &Connection) {
    let pixmap = observer.wire.generate_id().unwrap();
    observer
        .wire
        .create_pixmap(1, pixmap, observer.root(), 1, 1)
        .unwrap()
        .check()
        .unwrap();
    peer.wire.kill_client(pixmap).unwrap().check().unwrap();
}

pub struct Desk {
    wm: Arc<Wm>,
    app: RustConnection,
    pub target: u32,
    pub previous: u32,
    pub third: u32,
    pub frame: u32,
    finish: Arc<AtomicBool>,
    pump: Option<JoinHandle<()>>,
}

/// An independent X11 fixture client, optionally in a separate process.
pub struct PeerWindow {
    app: RustConnection,
    pub window: u32,
}

impl PeerWindow {
    pub fn open(display: &str, parent: Option<u32>) -> Self {
        let (app, screen) = x11rb::connect(Some(display)).unwrap();
        let root = app.setup().roots[screen].root;
        let window = window(
            &app,
            parent.unwrap_or(root),
            x::EventMask::KEY_PRESS
                | x::EventMask::KEY_RELEASE
                | x::EventMask::BUTTON_PRESS
                | x::EventMask::BUTTON_RELEASE,
        );
        set_fixture_title(&app, window, b"Editor window");
        if parent.is_some() {
            app.map_window(window).unwrap().check().unwrap();
        }
        Self { app, window }
    }

    pub fn key_events(&self) -> Vec<(u32, u8, bool, u16)> {
        key_events(&self.app)
    }

    pub fn button_events(&self) -> Vec<(u32, u8, bool)> {
        button_events(&self.app)
    }

    pub fn destroy(&self) {
        self.destroy_child(self.window);
    }

    pub fn child(&self) -> u32 {
        button_child(&self.app, self.window)
    }

    pub fn hide(&self, child: u32) {
        self.app.unmap_window(child).unwrap().check().unwrap();
    }

    pub fn withdraw(&self, root: u32) {
        withdraw(&self.app, root, self.window);
    }

    pub fn destroy_child(&self, window: u32) {
        self.app.destroy_window(window).unwrap().check().unwrap();
    }

    pub fn place(&self, point: (i32, i32)) {
        self.app
            .configure_window(
                self.window,
                &x::ConfigureWindowAux::new().x(point.0).y(point.1),
            )
            .unwrap()
            .check()
            .unwrap();
    }
}

fn button_child(app: &RustConnection, parent: u32) -> u32 {
    let child = window(
        app,
        parent,
        x::EventMask::BUTTON_PRESS | x::EventMask::BUTTON_RELEASE,
    );
    app.map_window(child).unwrap().check().unwrap();
    child
}

fn withdraw(app: &RustConnection, root: u32, target: u32) {
    app.unmap_window(target).unwrap().check().unwrap();
    app.send_event(
        false,
        root,
        x::EventMask::SUBSTRUCTURE_NOTIFY | x::EventMask::SUBSTRUCTURE_REDIRECT,
        x::UnmapNotifyEvent {
            response_type: x::UNMAP_NOTIFY_EVENT,
            sequence: 0,
            event: root,
            window: target,
            from_configure: false,
        },
    )
    .unwrap()
    .check()
    .unwrap();
}

pub struct ReleaseCatcher {
    client: RustConnection,
}

impl ReleaseCatcher {
    pub fn open(display: &str, wm_frame: Option<u32>) -> Self {
        let (client, screen) = x11rb::connect(Some(display)).unwrap();
        let root = client.setup().roots[screen].root;
        client
            .xinput_xi_query_version(2, 1)
            .unwrap()
            .reply()
            .unwrap();
        for window in std::iter::once(root).chain(wm_frame) {
            let mut core = x::EventMask::BUTTON_RELEASE;
            let mut xi2 = xinput::XIEventMask::BUTTON_RELEASE;
            if window == root {
                core |= x::EventMask::SUBSTRUCTURE_NOTIFY;
                xi2 |= xinput::XIEventMask::RAW_BUTTON_RELEASE;
            }
            client
                .change_window_attributes(
                    window,
                    &x::ChangeWindowAttributesAux::new().event_mask(core),
                )
                .unwrap()
                .check()
                .unwrap();
            client
                .xinput_xi_select_events(
                    window,
                    &[xinput::EventMask {
                        deviceid: u16::from(xinput::Device::ALL_MASTER),
                        mask: vec![xi2],
                    }],
                )
                .unwrap()
                .check()
                .unwrap();
        }
        Self { client }
    }

    pub fn trace(&self) -> Vec<(&'static str, u32, u32)> {
        self.client.get_input_focus().unwrap().reply().unwrap();
        let mut events = Vec::new();
        while let Some(event) = self.client.poll_for_event().unwrap() {
            match event {
                Event::MapNotify(e) => events.push(("map", e.window, 0)),
                Event::XinputRawButtonRelease(e) => events.push(("raw", 0, e.detail)),
                _ => events.extend(super::button::release_event(&event)),
            }
        }
        events
    }
}

struct Wm {
    x: RustConnection,
    root: u32,
    active: u32,
    last_active: AtomicU32,
    clients: u32,
    stack: u32,
    restack: u32,
    delay_ms: AtomicU64,
    messages: Mutex<Vec<u32>>,
    windows: Mutex<Vec<u32>>,
    next_target_front: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    next_previous_front: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    focus_held_on_next_front: Mutex<Option<u32>>,
    stack_held_on_next_front: Mutex<Option<u32>>,
    restacks: AtomicU64,
}

impl Desk {
    pub fn open(display: &str) -> Self {
        let (x, screen) = x11rb::connect(Some(display)).unwrap();
        let (app, _) = x11rb::connect(Some(display)).unwrap();
        let root = x.setup().roots[screen].root;
        x.change_window_attributes(
            root,
            &x::ChangeWindowAttributesAux::new().event_mask(x::EventMask::SUBSTRUCTURE_REDIRECT),
        )
        .unwrap()
        .check()
        .unwrap();
        let frame = window(&x, root, x::EventMask::NO_EVENT);
        x.map_window(frame).unwrap().check().unwrap();
        let create = || {
            let id = window(
                &app,
                root,
                x::EventMask::KEY_PRESS
                    | x::EventMask::KEY_RELEASE
                    | x::EventMask::BUTTON_PRESS
                    | x::EventMask::BUTTON_RELEASE,
            );
            x.reparent_window(id, frame, 10, 10)
                .unwrap()
                .check()
                .unwrap();
            x.map_window(id).unwrap().check().unwrap();
            id
        };
        let third = create();
        let previous = create();
        let target = create();
        let atom = |name| x.intern_atom(false, name).unwrap().reply().unwrap().atom;
        let active = atom(b"_NET_ACTIVE_WINDOW");
        set_fixture_title(&app, target, b"Editor window");
        set_fixture_title(&app, previous, b"Terminal window");
        let clients = atom(b"_NET_CLIENT_LIST");
        let stack = atom(b"_NET_CLIENT_LIST_STACKING");
        let restack = atom(b"_NET_RESTACK_WINDOW");
        let wm = Arc::new(Wm {
            x,
            root,
            active,
            last_active: AtomicU32::new(0),
            clients,
            stack,
            restack,
            delay_ms: AtomicU64::new(0),
            messages: Mutex::new(Vec::new()),
            windows: Mutex::new(vec![third, previous, target]),
            next_target_front: Mutex::new(None),
            next_previous_front: Mutex::new(None),
            focus_held_on_next_front: Mutex::new(None),
            stack_held_on_next_front: Mutex::new(None),
            restacks: AtomicU64::new(0),
        });
        wm.publish_stack();
        wm.focus(Some(target));
        let finish = Arc::new(AtomicBool::new(false));
        let worker = wm.clone();
        let stop = finish.clone();
        let pump = std::thread::spawn(move || {
            let mut delayed = None;
            while !stop.load(Ordering::Acquire) {
                if delayed.is_some_and(|when| Instant::now() >= when) {
                    delayed = None;
                    worker.activate(target);
                }
                if let Some(Event::ClientMessage(message)) = worker.x.poll_for_event().unwrap() {
                    let id = message.window;
                    if message.type_ == worker.active {
                        worker.messages.lock().unwrap().push(id);
                        if id == target {
                            match worker.delay_ms.load(Ordering::Relaxed) {
                                u64::MAX => {}
                                0 => {
                                    let after = worker.next_target_front.lock().unwrap().take();
                                    if let Some(after) = after {
                                        after();
                                    }
                                    worker.activate(id);
                                }
                                ms => delayed = Some(Instant::now() + Duration::from_millis(ms)),
                            }
                        } else {
                            if id == previous {
                                let before = worker.next_previous_front.lock().unwrap().take();
                                if let Some(before) = before {
                                    before();
                                }
                            }
                            worker.activate(id);
                        }
                    } else if message.type_ == worker.restack {
                        worker.restacks.fetch_add(1, Ordering::Relaxed);
                        let above = message.data.as_data32()[1];
                        let mut windows = worker.windows.lock().unwrap();
                        windows.retain(|&window| window != id);
                        let at = windows
                            .iter()
                            .position(|&window| window == above)
                            .unwrap_or(windows.len());
                        windows.insert(at, id);
                        drop(windows);
                        worker.publish_stack();
                    }
                }
                std::thread::sleep(Duration::from_millis(1));
            }
        });
        Self {
            wm,
            app,
            target,
            previous,
            third,
            frame,
            finish,
            pump: Some(pump),
        }
    }

    pub fn focus(&self, id: Option<u32>) {
        self.wm.focus(id);
    }

    pub fn focus_core_only(&self, id: u32) {
        self.wm.focus_core(id);
    }

    /// Send a keyboard focus change without waiting for the server: it is
    /// queued while another client holds the server grab. Returns once the
    /// request is written.
    pub fn send_focus_core_only(&self, id: u32) {
        let _ = self
            .wm
            .x
            .set_input_focus(x::InputFocus::PARENT, id, x11rb::CURRENT_TIME)
            .unwrap();
        self.wm.x.flush().unwrap();
    }

    /// The `_NET_RESTACK_WINDOW` requests the window manager has received.
    pub fn restack_requests(&self) -> u64 {
        self.wm.restacks.load(Ordering::Relaxed)
    }

    pub fn publish_active_only(&self, id: u32) {
        self.wm.set_active_property(Some(id));
    }
    pub fn active(&self) -> Option<u32> {
        let x = &self.wm;
        let value =
            x.x.get_property(false, x.root, x.active, x::AtomEnum::WINDOW, 0, 1)
                .unwrap()
                .reply()
                .unwrap();
        let mut ids = value.value32().unwrap();
        ids.next().filter(|&id| id != 0)
    }

    /// Fixture app state can be read even while another client owns the server.
    pub fn active_without_x(&self) -> Option<u32> {
        let active = self.wm.last_active.load(Ordering::Acquire);
        (active != 0).then_some(active)
    }
    pub fn requests(&self) -> Vec<u32> {
        self.wm.messages.lock().unwrap().clone()
    }
    pub fn stack(&self) -> Vec<u32> {
        self.wm.windows.lock().unwrap().clone()
    }
    pub fn delay(&self, ms: u64) {
        self.wm.delay_ms.store(ms, Ordering::Relaxed);
    }

    pub fn on_next_target_front(&self, action: impl FnOnce() + Send + 'static) {
        assert!(self
            .wm
            .next_target_front
            .lock()
            .unwrap()
            .replace(Box::new(action))
            .is_none());
    }

    /// The next time the window manager activates `id`, it raises and
    /// publishes it but leaves X keyboard focus where it is.
    pub fn hold_focus_on_next_front(&self, id: u32) {
        assert!(self
            .wm
            .focus_held_on_next_front
            .lock()
            .unwrap()
            .replace(id)
            .is_none());
    }

    /// The next time the window manager activates `id`, it focuses and
    /// publishes it without changing the stacking order.
    pub fn hold_stack_on_next_front(&self, id: u32) {
        assert!(self
            .wm
            .stack_held_on_next_front
            .lock()
            .unwrap()
            .replace(id)
            .is_none());
    }

    /// Publish no active window while keyboard focus stays where it is.
    pub fn clear_active_property(&self) {
        self.wm.set_active_property(None);
    }

    pub fn on_next_previous_front(&self, action: impl FnOnce() + Send + 'static) {
        assert!(self
            .wm
            .next_previous_front
            .lock()
            .unwrap()
            .replace(Box::new(action))
            .is_none());
    }

    pub fn key_events(&self) -> Vec<(u32, u8, bool, u16)> {
        key_events(&self.app)
    }

    pub fn button_events(&self) -> Vec<(u32, u8, bool)> {
        button_events(&self.app)
    }

    pub fn place_window(&self, id: u32, x: i32, y: i32) {
        self.app
            .configure_window(id, &x::ConfigureWindowAux::new().x(x).y(y))
            .unwrap()
            .check()
            .unwrap();
    }

    pub fn cover_target(&self, x: i32, y: i32) {
        self.app
            .configure_window(
                self.previous,
                &x::ConfigureWindowAux::new()
                    .x(x)
                    .y(y)
                    .stack_mode(x::StackMode::ABOVE),
            )
            .unwrap()
            .check()
            .unwrap();
    }

    pub fn grab_ancestor_button(&self, ancestor: u32, enabled: bool) {
        if enabled {
            super::button::grab_ancestor_button(&self.app, ancestor);
        } else {
            self.app
                .ungrab_button(x::ButtonIndex::M1, ancestor, x::ModMask::default())
                .unwrap()
                .check()
                .unwrap();
        }
    }

    pub fn expand_frame(&self) {
        self.wm
            .x
            .configure_window(
                self.frame,
                &x::ConfigureWindowAux::new().width(600).height(400),
            )
            .unwrap()
            .check()
            .unwrap();
    }

    pub fn destroy_target(&self) {
        self.app
            .destroy_window(self.target)
            .unwrap()
            .check()
            .unwrap();
    }

    pub fn replace_target_at_same_xid(&self, title: &[u8]) {
        self.destroy_target();
        create_window(
            &self.app,
            self.target,
            self.wm.root,
            x::EventMask::default(),
        );
        set_fixture_title(&self.app, self.target, title);
    }

    pub fn destroy_previous(&self) {
        self.app
            .destroy_window(self.previous)
            .unwrap()
            .check()
            .unwrap();
    }

    pub fn unmap_previous(&self) {
        self.app
            .unmap_window(self.previous)
            .unwrap()
            .check()
            .unwrap();
    }

    pub fn target_child(&self) -> u32 {
        button_child(&self.app, self.target)
    }

    pub fn nested_child(&self, parent: u32) -> u32 {
        button_child(&self.app, parent)
    }

    pub fn warp_pointer(&self, window: u32) {
        warp_pointer(&self.app, window);
    }

    pub fn hide_target_child(&self, child: u32) {
        self.app.unmap_window(child).unwrap().check().unwrap();
    }

    pub fn hide_siblings(&self) {
        for sibling in [self.previous, self.third] {
            self.app.unmap_window(sibling).unwrap().check().unwrap();
        }
    }

    pub fn withdraw_target(&self) {
        withdraw(&self.app, self.wm.root, self.target);
    }

    pub fn active_pointer_grab(&self, enable: bool) {
        if enable {
            let result = self
                .app
                .grab_pointer(
                    false,
                    self.target,
                    x::EventMask::BUTTON_PRESS | x::EventMask::BUTTON_RELEASE,
                    x::GrabMode::ASYNC,
                    x::GrabMode::ASYNC,
                    x11rb::NONE,
                    x11rb::NONE,
                    x11rb::CURRENT_TIME,
                )
                .unwrap()
                .reply()
                .unwrap();
            assert_eq!(result.status, x::GrabStatus::SUCCESS);
        } else {
            self.app
                .ungrab_pointer(x11rb::CURRENT_TIME)
                .unwrap()
                .check()
                .unwrap();
        }
    }

    pub fn adopt_client(&self, peer: u32) {
        self.wm
            .x
            .reparent_window(peer, self.frame, 10, 10)
            .unwrap()
            .check()
            .unwrap();
        self.wm.x.map_window(peer).unwrap().check().unwrap();
        self.wm.windows.lock().unwrap().insert(0, peer);
        self.wm.publish_stack();
    }

    /// Route a tap through Xvfb's non-XTEST slave, like a physical key.
    pub fn physical_keyboard_tap(&self, key: u8) -> u16 {
        let keyboard = self.physical_keyboard();
        self.device_key(keyboard, key, true);
        self.device_key(keyboard, key, false);
        keyboard
    }

    pub fn physical_keyboard(&self) -> u16 {
        self.app
            .xinput_xi_query_device(xinput::Device::ALL)
            .unwrap()
            .reply()
            .unwrap()
            .infos
            .into_iter()
            .find(|device| {
                device.enabled
                    && device.type_ == xinput::DeviceType::SLAVE_KEYBOARD
                    && device.name == b"Xvfb keyboard"
            })
            .expect("Xvfb physical keyboard")
            .deviceid
    }

    pub fn device_key(&self, keyboard: u16, key: u8, down: bool) {
        device_key(&self.app, keyboard, key, down);
    }

    pub fn device_key_is_down(&self, keyboard: u16, key: u8) -> bool {
        let states = self
            .app
            .xinput_query_device_state(u8::try_from(keyboard).unwrap())
            .unwrap()
            .reply()
            .unwrap();
        states.classes.iter().any(|state| match &state.data {
            xinput::InputStateData::Key(state) => {
                state.keys[usize::from(key / 8)] & (1 << (key % 8)) != 0
            }
            _ => false,
        })
    }

    pub fn lock_caps(&self) {
        self.lock_modifiers(u16::from(x::ModMask::LOCK) as u8, true);
    }

    pub fn lock_modifiers(&self, mask: u8, enable: bool) {
        assert!(
            self.app
                .xkb_use_extension(1, 0)
                .unwrap()
                .reply()
                .unwrap()
                .supported
        );
        let mask = x::ModMask::from(u16::from(mask));
        self.app
            .xkb_latch_lock_state(
                u16::from(xkb::ID::USE_CORE_KBD),
                mask,
                if enable { mask } else { x::ModMask::default() },
                false,
                xkb::Group::default(),
                x::ModMask::default(),
                false,
                0,
            )
            .unwrap()
            .check()
            .unwrap();
    }

    pub fn focus_child(&self, child: u32) {
        self.wm
            .x
            .set_input_focus(x::InputFocus::PARENT, child, x11rb::CURRENT_TIME)
            .unwrap()
            .check()
            .unwrap();
    }

    pub fn recreate(&self, id: u32, active: bool) {
        self.app.destroy_window(id).unwrap().check().unwrap();
        create_window(
            &self.app,
            id,
            self.wm.root,
            x::EventMask::KEY_PRESS | x::EventMask::KEY_RELEASE,
        );
        self.wm
            .x
            .reparent_window(id, self.frame, 10, 10)
            .unwrap()
            .check()
            .unwrap();
        self.wm.x.map_window(id).unwrap().check().unwrap();
        if active {
            self.focus(Some(id));
        }
    }

    pub fn core_grab(&self, window: u32, code: u8, mods: u8, enable: bool) {
        let mode = x::GrabMode::ASYNC;
        let mods = x::ModMask::from(u16::from(mods));
        if enable {
            self.wm
                .x
                .grab_key(false, window, mods, code, mode, mode)
                .unwrap()
                .check()
                .unwrap();
        } else {
            self.wm
                .x
                .ungrab_key(code, window, mods)
                .unwrap()
                .check()
                .unwrap();
        }
    }

    pub fn xi_grab(&self, code: u8, mods: u32, enable: bool) {
        self.xi_grab_for(
            self.wm.root,
            xinput::Device::ALL_MASTER.into(),
            code,
            mods,
            enable,
        );
    }

    pub fn xi_grab_for(&self, window: u32, id: u16, code: u8, mods: u32, enable: bool) {
        let x = &self.wm.x;
        x.xinput_xi_query_version(2, 1).unwrap().reply().unwrap();
        let kind = xinput::GrabType::KEYCODE;
        if enable {
            let reply = x
                .xinput_xi_passive_grab_device(
                    x11rb::CURRENT_TIME,
                    window,
                    0_u32,
                    u32::from(code),
                    id,
                    kind,
                    xinput::GrabMode22::ASYNC,
                    x::GrabMode::ASYNC,
                    xinput::GrabOwner::NO_OWNER,
                    &[u32::from(xinput::XIEventMask::KEY_PRESS)],
                    &[mods],
                )
                .unwrap()
                .reply()
                .unwrap();
            assert!(reply.modifiers.is_empty(), "{reply:?}");
        } else {
            x.xinput_xi_passive_ungrab_device(window, u32::from(code), id, kind, &[mods])
                .unwrap()
                .check()
                .unwrap();
        }
    }

    pub fn active_grab(&self, enable: bool) {
        let x = &self.wm.x;
        if enable {
            let reply = x
                .grab_keyboard(
                    false,
                    self.wm.root,
                    x11rb::CURRENT_TIME,
                    x::GrabMode::ASYNC,
                    x::GrabMode::ASYNC,
                )
                .unwrap()
                .reply()
                .unwrap();
            assert_eq!(reply.status, x::GrabStatus::SUCCESS);
        } else {
            x.ungrab_keyboard(x11rb::CURRENT_TIME)
                .unwrap()
                .check()
                .unwrap();
        }
    }

    pub fn active_xi_grab(&self, id: u16, legacy: bool) {
        let x = &self.wm.x;
        let mode = x::GrabMode::ASYNC;
        let status = if legacy {
            x.xinput_grab_device(
                self.target,
                x11rb::CURRENT_TIME,
                mode,
                mode,
                false,
                id as u8,
                &[],
            )
            .unwrap()
            .reply()
            .unwrap()
            .status
        } else {
            x.xinput_xi_grab_device(
                self.target,
                x11rb::CURRENT_TIME,
                x11rb::NONE,
                id,
                mode,
                mode,
                xinput::GrabOwner::NO_OWNER,
                &[],
            )
            .unwrap()
            .reply()
            .unwrap()
            .status
        };
        assert_eq!(status, x::GrabStatus::SUCCESS);
    }

    pub fn legacy_key_grab(&self, window: u32, code: u8, mods: u8, device: u16, modifier: u16) {
        let mode = x::GrabMode::ASYNC;
        self.wm
            .x
            .xinput_grab_device_key(
                window,
                x::ModMask::from(u16::from(mods)),
                modifier as u8,
                device as u8,
                code,
                mode,
                mode,
                false,
                &[],
            )
            .unwrap()
            .check()
            .unwrap();
    }
}

impl Drop for Desk {
    fn drop(&mut self) {
        self.finish.store(true, Ordering::Release);
        self.pump.take().unwrap().join().unwrap();
    }
}

impl Wm {
    fn set_active_property(&self, id: Option<u32>) {
        self.last_active.store(id.unwrap_or(0), Ordering::Release);
        self.x
            .change_property32(
                x::PropMode::REPLACE,
                self.root,
                self.active,
                x::AtomEnum::WINDOW,
                &[id.unwrap_or(0)],
            )
            .unwrap()
            .check()
            .unwrap();
    }

    fn focus(&self, id: Option<u32>) {
        // The driver reads _NET_ACTIVE_WINDOW before checking X input focus.
        // Do not announce the new active client before it actually has focus.
        self.focus_core(id.unwrap_or(self.root));
        self.set_active_property(id);
    }

    fn focus_core(&self, id: u32) {
        self.x
            .set_input_focus(x::InputFocus::PARENT, id, x11rb::CURRENT_TIME)
            .unwrap()
            .check()
            .unwrap();
    }

    fn publish_stack(&self) {
        let windows = self.windows.lock().unwrap();
        for property in [self.clients, self.stack] {
            self.x
                .change_property32(
                    x::PropMode::REPLACE,
                    self.root,
                    property,
                    x::AtomEnum::WINDOW,
                    &windows,
                )
                .unwrap()
                .check()
                .unwrap();
        }
    }

    fn activate(&self, id: u32) {
        let keep_stack = {
            let mut held = self.stack_held_on_next_front.lock().unwrap();
            if *held == Some(id) {
                held.take().is_some()
            } else {
                false
            }
        };
        if !keep_stack {
            let mut windows = self.windows.lock().unwrap();
            windows.retain(|&window| window != id);
            windows.push(id);
            drop(windows);
            self.publish_stack();
        }
        let held = {
            let mut held = self.focus_held_on_next_front.lock().unwrap();
            if *held == Some(id) {
                held.take()
            } else {
                None
            }
        };
        if held.is_some() {
            // Like a window manager waiting on WM_TAKE_FOCUS: the window is
            // raised and published active, but keyboard focus stays put.
            self.set_active_property(Some(id));
        } else {
            self.focus(Some(id));
        }
    }
}

fn window(c: &RustConnection, parent: u32, mask: x::EventMask) -> u32 {
    let id = c.generate_id().unwrap();
    create_window(c, id, parent, mask);
    id
}

fn set_fixture_title(app: &RustConnection, window: u32, title: &[u8]) {
    let atom = |name| app.intern_atom(false, name).unwrap().reply().unwrap().atom;
    app.change_property8(
        x::PropMode::REPLACE,
        window,
        atom(b"_NET_WM_NAME"),
        atom(b"UTF8_STRING"),
        title,
    )
    .unwrap()
    .check()
    .unwrap();
}

fn key_events(app: &RustConnection) -> Vec<(u32, u8, bool, u16)> {
    app.get_input_focus().unwrap().reply().unwrap();
    let mut result = Vec::new();
    while let Some(event) = app.poll_for_event().unwrap() {
        match event {
            Event::KeyPress(e) => result.push((e.event, e.detail, true, e.state.into())),
            Event::KeyRelease(e) => result.push((e.event, e.detail, false, e.state.into())),
            _ => {}
        }
    }
    result
}

fn button_events(app: &RustConnection) -> Vec<(u32, u8, bool)> {
    app.get_input_focus().unwrap().reply().unwrap();
    let mut events = Vec::new();
    while let Some(event) = app.poll_for_event().unwrap() {
        match event {
            Event::ButtonPress(e) => events.push((e.event, e.detail, true)),
            Event::ButtonRelease(e) => events.push((e.event, e.detail, false)),
            _ => {}
        }
    }
    events
}

fn create_window(c: &RustConnection, id: u32, parent: u32, mask: x::EventMask) {
    c.create_window(
        0,
        id,
        parent,
        25,
        25,
        160,
        110,
        0,
        x::WindowClass::INPUT_OUTPUT,
        0,
        &x::CreateWindowAux::new().event_mask(mask),
    )
    .unwrap()
    .check()
    .unwrap();
}
