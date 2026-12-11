use x11rb::protocol::xinput::{self, ConnectionExt as _};
use x11rb::protocol::xkb::ConnectionExt as _;
use x11rb::protocol::xproto::{self as x, ConnectionExt as _};

use super::{check_request_deadline, Connection, Error, KeyboardGrab};

#[derive(Clone)]
pub struct KeyboardGrabMods {
    pub master: GrabModState,
    pub legacy: Vec<(u8, GrabModState)>,
}

#[derive(Clone, Copy)]
pub struct GrabModState {
    pub derived: u8,
    pub effective: u8,
}

impl GrabModState {
    fn masks(self) -> Result<impl Iterator<Item = u8>, Error> {
        // Xorg can retain an earlier grab mask after a controls change. It
        // can only remove bits from the effective state. Probe every subset
        // in addition to the derived mask, or refuse excessive work outright.
        if self.effective.count_ones() > 4 {
            return Err(Error::Unreadable);
        }
        Ok(std::iter::once(self.derived).chain(
            std::iter::successors(Some(self.effective), move |&mask| {
                (mask != 0).then(|| (mask - 1) & self.effective)
            })
            .filter(move |&mask| mask != self.derived),
        ))
    }
}

impl Connection {
    pub(in crate::x11) fn note_probe_focus(
        &self,
        sequence: u64,
        mode: x::NotifyMode,
    ) -> Result<(), Error> {
        let mut pending = self.probe_focus.lock().map_err(|_| Error::Unreadable)?;
        // A probe may send NotifyGrab/NotifyUngrab without changing the
        // underlying X input focus. Match only our checked requests.
        if pending.len() >= 64 {
            return Err(Error::Unreadable);
        }
        pending.push((sequence, mode));
        Ok(())
    }

    pub fn pointer_child(&self, window: u32) -> Result<Option<u32>, Error> {
        check_request_deadline()?;
        let pointer = self
            .send_read(|| self.wire.query_pointer(window))?
            .reply()?;
        if !pointer.same_screen || pointer.root != self.root() {
            return Err(Error::Unreadable);
        }
        Ok((pointer.child != x11rb::NONE).then_some(pointer.child))
    }
}

impl KeyboardGrab<'_> {
    pub fn probe_active_keyboard(&self, window: u32, devices: (u16, u16)) -> Result<(), Error> {
        check_request_deadline()?;
        self.x.probe_core_active_keyboard(window, true)?;
        for device in [devices.0, devices.1] {
            self.probe_xi2_active(window, device)?;
            if let Ok(device) = u8::try_from(device) {
                self.probe_legacy_active(window, device)?;
            }
        }
        Ok(())
    }

    fn probe_xi2_active(&self, window: u32, device: u16) -> Result<(), Error> {
        let x = self.x;
        let mode = x::GrabMode::ASYNC;
        x.probe_grab(
            || {
                let grab = x.wire.xinput_xi_grab_device(
                    window,
                    x11rb::CURRENT_TIME,
                    x11rb::NONE,
                    device,
                    mode,
                    mode,
                    xinput::GrabOwner::NO_OWNER,
                    &[],
                )?;
                x.note_probe_focus(grab.sequence_number(), x::NotifyMode::GRAB)?;
                grabbed(grab.reply()?.status)
            },
            || {
                let ungrab = x
                    .wire
                    .xinput_xi_ungrab_device(x11rb::CURRENT_TIME, device)?;
                x.note_probe_focus(ungrab.sequence_number(), x::NotifyMode::UNGRAB)?;
                Ok(ungrab.check()?)
            },
        )
    }

    fn probe_legacy_active(&self, window: u32, device: u8) -> Result<(), Error> {
        let x = self.x;
        let mode = x::GrabMode::ASYNC;
        x.probe_grab(
            || {
                let grab = x.wire.xinput_grab_device(
                    window,
                    x11rb::CURRENT_TIME,
                    mode,
                    mode,
                    false,
                    device,
                    &[],
                )?;
                x.note_probe_focus(grab.sequence_number(), x::NotifyMode::GRAB)?;
                grabbed(grab.reply()?.status)
            },
            || {
                let ungrab = x.wire.xinput_ungrab_device(x11rb::CURRENT_TIME, device)?;
                x.note_probe_focus(ungrab.sequence_number(), x::NotifyMode::UNGRAB)?;
                Ok(ungrab.check()?)
            },
        )
    }

    pub fn read_grab_mods(&self, master: u16) -> Result<KeyboardGrabMods, Error> {
        check_request_deadline()?;
        let wire = &self.x.wire;
        let devices = wire.xinput_xi_query_device(xinput::Device::ALL)?.reply()?;
        let keys = devices
            .infos
            .into_iter()
            .filter(|info| {
                info.classes
                    .iter()
                    .any(|class| class.data.as_key().is_some())
            })
            .filter_map(|info| u8::try_from(info.deviceid).ok());
        let mut master_mods = None;
        // XI1 can name any keyboard as the modifier device. Pipeline the
        // state and controls reads so each device doesn't add two round trips.
        let queries = keys
            .map(|device| {
                let id = u16::from(device);
                Ok::<_, Error>((device, wire.xkb_get_state(id)?, wire.xkb_get_controls(id)?))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let mut legacy = Vec::with_capacity(queries.len());
        for (device, state, controls) in queries {
            let state = state.reply()?;
            let controls = controls.reply()?;
            if state.device_id != device || controls.device_id != device {
                return Err(Error::Unreadable);
            }
            // Xorg's GetState omits grabMods. Reproduce XkbComputeDerivedState
            // with the real masks from GetControls, including virtual mappings.
            let base = u16::from(state.base_mods | state.latched_mods) as u8;
            let effective = base | u16::from(state.locked_mods) as u8;
            let internal = u16::from(controls.internal_mods_mask) as u8;
            let ignore_lock = u16::from(controls.ignore_lock_mods_mask) as u8;
            let mods = GrabModState {
                derived: (effective & !internal & !ignore_lock) | (base & ignore_lock),
                effective,
            };
            if u16::from(device) == master {
                master_mods = Some(mods);
            }
            legacy.push((device, mods));
        }
        Ok(KeyboardGrabMods {
            master: master_mods.ok_or(Error::Unreadable)?,
            legacy,
        })
    }

    pub fn probe_passive_key(
        &self,
        window: u32,
        key: u8,
        devices: (u16, u16),
        mods: &KeyboardGrabMods,
    ) -> Result<(), Error> {
        check_request_deadline()?;
        let master_masks = mods.master.masks()?.collect::<Vec<_>>();
        let legacy_masks = mods
            .legacy
            .iter()
            .map(|&(modifier, state)| Ok((modifier, state.masks()?.collect::<Vec<_>>())))
            .collect::<Result<Vec<_>, Error>>()?;
        #[cfg(feature = "x11-test-support")]
        if std::mem::take(
            &mut self
                .x
                .button_probe
                .lock()
                .unwrap()
                .fail_keyboard_passive_probe,
        ) {
            return Err(Error::Unreadable);
        }
        // An activated passive core key grab would decide which master this
        // client's core XTEST pointer input reaches, like any grab probe.
        let _route =
            crate::x11::button::PointerRoute::try_enter(self.x).ok_or(Error::Unreadable)?;
        let acquired = self
            .passive_batch(window, key, devices, &master_masks, &legacy_masks)
            .inspect_err(|_| self.x.disconnect())?;
        acquired.then_some(()).ok_or(Error::Unreadable)
    }

    fn passive_batch(
        &self,
        window: u32,
        key: u8,
        devices: (u16, u16),
        master_masks: &[u8],
        legacy_masks: &[(u8, Vec<u8>)],
    ) -> Result<bool, Error> {
        let wire = &self.x.wire;
        let mode = x::GrabMode::ASYNC;
        let mut grabs = Vec::new();
        let mut xi2_grabs = Vec::new();
        let mut releases = Vec::new();
        for &mods in master_masks {
            let mask = x::ModMask::from(u16::from(mods));
            grabs.push(wire.grab_key(false, window, mask, key, mode, mode)?);
            releases.push(wire.ungrab_key(key, window, mask)?);
        }
        releases.push(wire.ungrab_keyboard(x11rb::CURRENT_TIME)?);
        for device in [devices.0, devices.1] {
            let kind = xinput::GrabType::KEYCODE;
            // A concrete master matches XIAllMasterDevices grabs as well.
            // The XTEST slave needs its own probe.
            for &mods in master_masks {
                let mods = [u32::from(mods)];
                xi2_grabs.push(wire.xinput_xi_passive_grab_device(
                    x11rb::CURRENT_TIME,
                    window,
                    x11rb::NONE,
                    u32::from(key),
                    device,
                    kind,
                    xinput::GrabMode22::ASYNC,
                    mode,
                    xinput::GrabOwner::NO_OWNER,
                    &[u32::from(xinput::XIEventMask::KEY_PRESS)],
                    &mods,
                )?);
                releases.push(wire.xinput_xi_passive_ungrab_device(
                    window,
                    u32::from(key),
                    device,
                    kind,
                    &mods,
                )?);
            }
            releases.push(wire.xinput_xi_ungrab_device(x11rb::CURRENT_TIME, device)?);
            if let Ok(device) = u8::try_from(device) {
                for (modifier, masks) in legacy_masks {
                    for &mods in masks {
                        let mask = x::ModMask::from(u16::from(mods));
                        grabs.push(wire.xinput_grab_device_key(
                            window,
                            mask,
                            *modifier,
                            device,
                            key,
                            mode,
                            mode,
                            false,
                            &[],
                        )?);
                        releases.push(
                            wire.xinput_ungrab_device_key(window, mask, *modifier, key, device)?,
                        );
                    }
                }
                releases.push(wire.xinput_ungrab_device(x11rb::CURRENT_TIME, device)?);
            }
        }
        // Every install has a matching removal even if another client owns
        // the combination. Confirm the batch with one round trip, then check
        // the result of each individual request.
        self.x.check()?;
        for released in releases {
            released.check()?;
        }
        let mut clear = true;
        for grab in grabs {
            clear &= grab.check().is_ok();
        }
        for grab in xi2_grabs {
            clear &= grab.reply().is_ok_and(|reply| reply.modifiers.is_empty());
        }
        Ok(clear)
    }
}

fn grabbed(status: x::GrabStatus) -> Result<(), Error> {
    (status == x::GrabStatus::SUCCESS)
        .then_some(())
        .ok_or(Error::Unreadable)
}
