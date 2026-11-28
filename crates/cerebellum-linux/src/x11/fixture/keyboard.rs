//! Reparenting EWMH keyboard fixture on an isolated display.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use x11rb::connection::{Connection as _, RequestConnection as _};
use x11rb::protocol::xinput::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{self as x, ConnectionExt as _};
use x11rb::protocol::xtest::ConnectionExt as _;
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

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

struct Wm {
    x: RustConnection,
    root: u32,
    active: u32,
    stack: u32,
    restack: u32,
    delay_ms: AtomicU64,
    messages: Mutex<Vec<u32>>,
    windows: Mutex<Vec<u32>>,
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
                x::EventMask::KEY_PRESS | x::EventMask::KEY_RELEASE,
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
        let stack = atom(b"_NET_CLIENT_LIST_STACKING");
        let restack = atom(b"_NET_RESTACK_WINDOW");
        let wm = Arc::new(Wm {
            x,
            root,
            active,
            stack,
            restack,
            delay_ms: AtomicU64::new(0),
            messages: Mutex::new(Vec::new()),
            windows: Mutex::new(vec![third, previous, target]),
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
                                0 => worker.activate(id),
                                ms => delayed = Some(Instant::now() + Duration::from_millis(ms)),
                            }
                        } else {
                            worker.activate(id);
                        }
                    } else if message.type_ == worker.restack {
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
    pub fn requests(&self) -> Vec<u32> {
        self.wm.messages.lock().unwrap().clone()
    }
    pub fn stack(&self) -> Vec<u32> {
        self.wm.windows.lock().unwrap().clone()
    }
    pub fn delay(&self, ms: u64) {
        self.wm.delay_ms.store(ms, Ordering::Relaxed);
    }

    pub fn key_events(&self) -> Vec<(u32, u8, bool, u16)> {
        self.app.get_input_focus().unwrap().reply().unwrap();
        let mut result = Vec::new();
        while let Some(event) = self.app.poll_for_event().unwrap() {
            match event {
                Event::KeyPress(e) => result.push((e.event, e.detail, true, e.state.into())),
                Event::KeyRelease(e) => result.push((e.event, e.detail, false, e.state.into())),
                _ => {}
            }
        }
        result
    }

    /// Route a tap through Xvfb's non-XTEST slave, like a physical key.
    pub fn physical_keyboard_tap(&self, key: u8) -> u16 {
        let keyboard = self
            .app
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
            .deviceid;
        let xi = self
            .app
            .extension_information(xinput::X11_EXTENSION_NAME)
            .unwrap()
            .unwrap();
        for event in [
            xinput::DEVICE_KEY_PRESS_EVENT,
            xinput::DEVICE_KEY_RELEASE_EVENT,
        ] {
            // The core event form ignores deviceid and always uses the XTEST slave.
            self.app
                .xtest_fake_input(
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
        keyboard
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
        let x = &self.wm.x;
        x.xinput_xi_query_version(2, 1).unwrap().reply().unwrap();
        let kind = xinput::GrabType::KEYCODE;
        let id = xinput::Device::ALL_MASTER;
        if enable {
            let reply = x
                .xinput_xi_passive_grab_device(
                    x11rb::CURRENT_TIME,
                    self.wm.root,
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
            x.xinput_xi_passive_ungrab_device(self.wm.root, u32::from(code), id, kind, &[mods])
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
}

impl Drop for Desk {
    fn drop(&mut self) {
        self.finish.store(true, Ordering::Release);
        self.pump.take().unwrap().join().unwrap();
    }
}

impl Wm {
    fn focus(&self, id: Option<u32>) {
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
        self.x
            .set_input_focus(
                x::InputFocus::PARENT,
                id.unwrap_or(self.root),
                x11rb::CURRENT_TIME,
            )
            .unwrap()
            .check()
            .unwrap();
    }

    fn publish_stack(&self) {
        self.x
            .change_property32(
                x::PropMode::REPLACE,
                self.root,
                self.stack,
                x::AtomEnum::WINDOW,
                &self.windows.lock().unwrap(),
            )
            .unwrap()
            .check()
            .unwrap();
    }

    fn activate(&self, id: u32) {
        let mut windows = self.windows.lock().unwrap();
        windows.retain(|&window| window != id);
        windows.push(id);
        drop(windows);
        self.publish_stack();
        self.focus(Some(id));
    }
}

fn window(c: &RustConnection, parent: u32, mask: x::EventMask) -> u32 {
    let id = c.generate_id().unwrap();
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
    id
}
