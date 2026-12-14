//! Check the sampled focus and delivery path before sending X11 keyboard input.

use cerebellum_linux::x11::{Connection, KeyboardGrab, Rect};

use super::Target;
use crate::platform::linux::input::{ancestors, keyboard::Step, FOCUS};
use crate::platform::linux::{kernel_generation, pointer::client_geometry};

pub(in crate::platform::linux) const UNREADABLE: &str = "focus_unreadable";
pub(super) const GRABBED: &str = "key_grabbed_elsewhere";

#[derive(PartialEq, Eq)]
pub(super) struct DeliveryPath {
    windows: Vec<u32>,
    focus_index: usize,
}

impl DeliveryPath {
    pub(super) fn read(target: &Target<'_>) -> Result<Self, &'static str> {
        let x = &target.seat.connection;
        let focus = x.input_focus().map_err(|_| UNREADABLE)?.ok_or(UNREADABLE)?;
        let mut windows = ancestors(x, focus)?;
        windows.reverse();
        let focus_index = windows.len() - 1;
        let xid = target.window.id;
        if !windows.contains(&xid) {
            return Err(FOCUS);
        }
        require_pointer_independent_route(x, focus)?;
        let mask = x.resource_id_mask();
        let base = xid & !mask;
        if mask == 0 || x.resource_client(xid) != Ok(base) {
            return Err(UNREADABLE);
        }
        // XRes identifies the owner of the source and focus windows, not the
        // subscribers: a same-user X client that selects key events on a window
        // in the delivery path can receive or take the keystrokes, and cerebellum can't detect it.
        for &window in &windows[focus_index..] {
            if window != xid && (window & !mask != base || x.resource_client(window) != Ok(base)) {
                return Err(UNREADABLE);
            }
        }
        Ok(Self {
            windows,
            focus_index,
        })
    }

    /// Probe for passive keyboard grabs that would take this down. Ordinary hardware
    /// input between this probe and the XTEST write can switch on a passive grab that
    /// another program running as the same user installed, and that program then takes
    /// the key with no focus or child-window change to detect. This is an accepted limit;
    /// the person-input observer stops the call afterwards but cannot prevent this one key,
    /// and the window is usually under 2 ms.
    pub(super) fn probe_passive_down(
        &self,
        grab: &KeyboardGrab<'_>,
        devices: (u16, u16),
        step: Step,
        chord_suffix: &[Step],
    ) -> Result<(), &'static str> {
        if chord_suffix.iter().any(|next| next.down()) {
            let start = grab.read_grab_mods(devices.1).map_err(|_| GRABBED)?;
            for next in chord_suffix.iter().filter(|next| next.down()) {
                // This preview can only reject an already registered chord
                // grab before sending any modifier. It can't admit a down.
                let mut prospective = start.clone();
                prospective.master.derived |= next.own_mods();
                prospective.master.effective |= next.own_mods();
                for (id, mods) in &mut prospective.legacy {
                    if [devices.0, devices.1].contains(&u16::from(*id)) {
                        mods.derived |= next.own_mods();
                        mods.effective |= next.own_mods();
                    }
                }
                for &window in &self.windows {
                    grab.probe_passive_key(window, next.code(), devices, &prospective)
                        .map_err(|_| GRABBED)?;
                }
            }
        }
        let current = grab.read_grab_mods(devices.1).map_err(|_| GRABBED)?;
        for &window in &self.windows {
            grab.probe_passive_key(window, step.code(), devices, &current)
                .map_err(|_| GRABBED)?;
        }
        Ok(())
    }

    // The ancestry is stable while we hold GrabServer, and the route does not
    // depend on the pointer. Re-read the focus without repeating XRes calls.
    pub(super) fn check(&self, x: &Connection) -> Result<(), &'static str> {
        if x.input_focus().map_err(|_| FOCUS)? != self.windows.get(self.focus_index).copied() {
            return Err(FOCUS);
        }
        Ok(())
    }
}

/// X starts keyboard delivery at the window under the pointer when that
/// window is inside the focus window, and at the focus window otherwise.
/// GrabServer holds back other clients' requests, so nothing can create or
/// map a child of the focus window until the grab ends, but it does not stop
/// the person moving the pointer. Without a mapped child, every pointer
/// position starts delivery at the focus window, so the route checked under
/// the grab is the route the key takes. With one, a pointer move between the
/// last check and the send could change the starting window unseen, so the
/// route is refused rather than sampled.
fn require_pointer_independent_route(x: &Connection, focus: u32) -> Result<(), &'static str> {
    for child in x.tree(focus).map_err(|_| UNREADABLE)?.children {
        if x.window_mapped(child).map_err(|_| UNREADABLE)? {
            return Err(UNREADABLE);
        }
    }
    Ok(())
}

pub(super) struct WindowSnapshot {
    geometry: Rect,
    has_extents: bool,
}

impl WindowSnapshot {
    pub(super) fn read(
        target: &Target<'_>,
        extents: Option<(i32, i32, i32, i32)>,
    ) -> Result<Self, &'static str> {
        let geometry = geometry(target)?;
        #[cfg(feature = "desk-probe")]
        cerebellum_linux::desk_trace::note(
            "keyboard",
            "pre-grab AT-SPI screen extents and X client geometry",
            format_args!("extents={extents:?} client={geometry:?}"),
        );
        if extents.is_some_and(|extents| !contains(geometry, extents)) {
            return Err(UNREADABLE);
        }
        Ok(Self {
            geometry,
            has_extents: extents.is_some(),
        })
    }

    pub(super) fn require_unchanged(&self, target: &Target<'_>) -> Result<(), &'static str> {
        let now = desk_step!(
            "keyboard",
            "under-grab X geometry re-read",
            geometry(target)
        )?;
        if now != self.geometry {
            return Err(UNREADABLE);
        }
        if self.has_extents {
            return Ok(());
        }
        desk_step!(
            "keyboard",
            "under-grab window proof by single mapped client",
            require_only_mapped_window(target)
        )
    }
}

fn geometry(target: &Target<'_>) -> Result<Rect, &'static str> {
    client_geometry(&target.seat.connection, target.window.id, target.grant).map_err(|_| UNREADABLE)
}

fn contains(client: Rect, (x, y, width, height): (i32, i32, i32, i32)) -> bool {
    // A few pixels allow for rounding and edges without using the WM frame.
    const SLOP: i64 = 3;
    let (left, top) = (i64::from(client.x), i64::from(client.y));
    let (x, y) = (i64::from(x), i64::from(y));
    x >= left - SLOP
        && y >= top - SLOP
        && x + i64::from(width) <= left + i64::from(client.width) + SLOP
        && y + i64::from(height) <= top + i64::from(client.height) + SLOP
}

fn require_only_mapped_window(target: &Target<'_>) -> Result<(), &'static str> {
    let x = &target.seat.connection;
    let generation = (
        target.grant.pid,
        kernel_generation(&target.grant.process_generation_evidence),
    );
    let mut found = false;
    for window in x.client_windows().map_err(|_| UNREADABLE)? {
        let pid = x
            .owner_pid(window)
            .map_err(|_| UNREADABLE)?
            .ok_or(UNREADABLE)?;
        if pid != generation.0 || !x.window_mapped(window).map_err(|_| UNREADABLE)? {
            continue;
        }
        if x.window_generation(window).map_err(|_| UNREADABLE)? != generation {
            return Err(UNREADABLE);
        }
        if found || window != target.window.id {
            #[cfg(feature = "desk-probe")]
            cerebellum_linux::desk_trace::note(
                "keyboard",
                "under-grab ambiguous mapped windows without AT-SPI extents",
                format_args!(
                    "target={:#x} unexpected_client={window:#x}",
                    target.window.id
                ),
            );
            return Err(UNREADABLE);
        }
        found = true;
    }
    found.then_some(()).ok_or(UNREADABLE)
}
