use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use cerebellum_linux::x11::fixture::button::{
    self, SyncGrabOwner, ASYNC_POINTER, REPLAY_POINTER, SYNC_POINTER,
};
use cerebellum_linux::x11::fixture::keyboard::PeerWindow;
use cerebellum_linux::x11::{ButtonDelivery, ButtonRecorder};

use super::super::{Event, Held, LEFT};
use super::*;
use crate::platform::linux::input::{self, late_release, Observation, PointerPress};
use crate::platform::HeldStateDisposition;

const APPROVED: u32 = 0x60_0000;
const WM: u32 = 0x20_0000;
const OTHER: u32 = 0x40_0000;
const PRESS_TIME: u32 = 1_000;

fn delivery(recipient: u32, time: u32, down: bool) -> Recorded {
    Recorded::Delivery(ButtonDelivery {
        recipient,
        event: 1,
        root: 1,
        time,
        detail: 1,
        down,
    })
}

fn allow(client: u32, kind: AllowKind, mode: u8) -> Recorded {
    Recorded::Allow(AllowRequest { client, kind, mode })
}

fn watch() -> Watch {
    Watch::new(Some(APPROVED), Some(PRESS_TIME))
}

#[test]
fn nothing_recorded_posts_without_a_wait() {
    let mut watch = watch();
    watch.take(&[delivery(APPROVED, PRESS_TIME, true)]);
    assert_eq!(watch.step(), Step::Post);
    // A replay request with no grab delivery (an XI2 grab) gets no wait.
    watch.take(&[
        delivery(APPROVED, PRESS_TIME, true),
        allow(WM, AllowKind::XInput2, 2),
    ]);
    assert_eq!(watch.step(), Step::Post);
}

#[test]
fn grab_waits_for_its_owner_replay_recorded_after_the_delivery() {
    // A request the grab owner sent before the delivery is not its answer.
    let mut records = vec![
        allow(WM, AllowKind::Core, 2),
        delivery(WM, PRESS_TIME, true),
    ];
    let mut watch = watch();
    watch.take(&records);
    assert_eq!(watch.step(), Step::Wait);
    // Another client's replay does not release this grab.
    records.push(allow(OTHER, AllowKind::Core, 2));
    watch.take(&records);
    assert_eq!(watch.step(), Step::Wait);
    records.push(allow(WM, AllowKind::Core, 2));
    watch.take(&records);
    assert_eq!(watch.step(), Step::Confirm);
}

#[test]
fn a_press_for_another_time_or_to_the_target_is_no_grab() {
    let mut watch = watch();
    watch.take(&[
        delivery(WM, PRESS_TIME + 1, true),
        delivery(WM, PRESS_TIME, false),
    ]);
    assert_eq!(watch.step(), Step::Post);
    // Without the target's client base, a grab cannot be told apart.
    let mut unproved = Watch::new(None, Some(PRESS_TIME));
    unproved.take(&[delivery(WM, PRESS_TIME, true)]);
    assert_eq!(unproved.step(), Step::Post);
}

#[test]
fn sync_modes_keep_the_wait_going() {
    for (kind, sync, thaw) in [
        (AllowKind::Core, 1, 0),
        (AllowKind::Core, 7, 6),
        (AllowKind::XInput2, 1, 2),
        (AllowKind::XInput1, 1, 2),
    ] {
        let mut records = vec![delivery(WM, PRESS_TIME, true), allow(WM, kind, sync)];
        let mut watch = watch();
        watch.take(&records);
        assert_eq!(watch.step(), Step::Wait, "{kind:?} {sync}");
        records.push(allow(WM, kind, thaw));
        watch.take(&records);
        assert_eq!(watch.step(), Step::Confirm, "{kind:?} {thaw}");
    }
    // Keyboard-only core modes leave the pointer frozen.
    for mode in [3, 4, 5] {
        assert!(!ends_freeze(AllowRequest {
            client: WM,
            kind: AllowKind::Core,
            mode,
        }));
    }
}

#[test]
fn wait_ends_by_the_press_bound_or_before_the_posting_cutoff() {
    let posted = Instant::now();
    let press = Press {
        time: None,
        approved_client: None,
        posted_at: posted,
    };
    assert_eq!(wait_end(&press, None), posted + PRESS_BOUND);
    let far = posted + Duration::from_secs(5);
    assert_eq!(wait_end(&press, Some(far)), posted + PRESS_BOUND);
    let near = posted + Duration::from_millis(200);
    assert_eq!(
        wait_end(&press, Some(near)),
        near - REPLAY_WAIT_RELEASE_RESERVE
    );
    assert!(PRESS_BOUND < Duration::from_millis(500));
}

// The tests below need a private Xvfb display. A `SyncGrabOwner` stands in
// for a window manager's synchronous click-to-focus grab on the target.

struct Rig {
    display: String,
    seat: Arc<Seat>,
    target: PeerWindow,
    recorder: ButtonRecorder,
}

fn rig() -> Rig {
    let display = std::env::var("CK_X11_POINTER_DISPLAY").unwrap();
    let authority = std::env::var_os("XAUTHORITY").unwrap();
    let server = x11::ProvenX11Server::for_fixture(&display, Some(authority.as_ref())).unwrap();
    let seat = Arc::new(Seat::open_proven(&server).unwrap());
    let target = PeerWindow::open(&display, Some(seat.connection.root()));
    seat.connection.post_pointer_motion((45, 45)).unwrap();
    let recorder = seat.connection.button_recorder().unwrap();
    Rig {
        display,
        seat,
        target,
        recorder,
    }
}

impl Rig {
    fn press(&self) -> (Held<'_>, Press) {
        let x = &self.seat.connection;
        let window = Arc::new(self.seat.record(self.target.window).unwrap());
        let press = PointerPress::new(window.clone(), window).unwrap();
        let approved_client = press.approved_client;
        assert!(approved_client.is_some());
        let sample = self.seat.sample().unwrap();
        let mut held = Held {
            seat: &self.seat,
            press: Some((LEFT, press)),
            debt: None,
            capture: Some(self.recorder.start(x).unwrap()),
            deadline: None,
        };
        let posted_at = Instant::now();
        let down = self
            .seat
            .post_pointer(
                Event::Button(LEFT, true),
                sample.inputs,
                Some(x.prepare_pointer_press(LEFT)),
                &mut held.debt,
                &mut held.capture,
                || Ok(()),
            )
            .unwrap()
            .unwrap();
        let press = Press {
            time: down.button_time,
            approved_client,
            posted_at,
        };
        (held, press)
    }

    fn release<'a>(&'a self, held: &mut Held<'a>) -> Result<Observation, &'static str> {
        let sample = self.seat.sample().unwrap();
        self.seat
            .post_pointer(
                Event::Button(LEFT, false),
                sample.inputs,
                None,
                &mut held.debt,
                &mut held.capture,
                || Ok(()),
            )
            .unwrap()
    }

    fn all_up(&self) -> bool {
        self.seat
            .connection
            .reopen_proven()
            .unwrap()
            .all_master_pointer_buttons()
            .unwrap()
            .iter()
            .all(|(_, mask)| mask.iter().all(|&word| word == 0))
    }

    /// Count every up this seat's connection sends from now on.
    fn count_ups(&self) -> Arc<AtomicBool> {
        let sent = Arc::new(AtomicBool::new(false));
        let seen = sent.clone();
        button::before_next_button_release(&self.seat.connection, move |_| {
            seen.store(true, Ordering::Release)
        });
        sent
    }
}

#[test]
#[ignore = "ci: x11 noreset"]
fn native_x11_release_waits_for_the_grab_owner_replay() {
    let rig = rig();
    let owner = SyncGrabOwner::open(
        &rig.display,
        rig.target.window,
        vec![(Duration::from_millis(40), REPLAY_POINTER)],
    );
    let (mut held, press) = rig.press();
    let end = wait_end(&press, None);
    await_press_replay(&rig.seat, &mut held.capture, &press, end, &mut || Ok(())).unwrap();
    assert!(press.posted_at.elapsed() >= Duration::from_millis(40));
    let released = rig.release(&mut held);
    assert!(released.is_ok(), "the first drain had no release echo");
    assert_eq!(owner.finish().len(), 1);
    assert!(rig.seat.is_live());
    assert!(rig.all_up());
    assert_eq!(
        rig.target.button_events(),
        [
            (rig.target.window, LEFT, true),
            (rig.target.window, LEFT, false)
        ]
    );
}

#[test]
#[ignore = "ci: x11 noreset"]
fn native_x11_replay_wait_ends_at_the_bound_and_releases_once() {
    let rig = rig();
    // The owner keeps its grab past the wait and the late drain, then lets
    // the pointer go asynchronously without a replay.
    let owner = SyncGrabOwner::open(
        &rig.display,
        rig.target.window,
        vec![(Duration::from_millis(450), ASYNC_POINTER)],
    );
    let (mut held, press) = rig.press();
    let end = wait_end(&press, None);
    await_press_replay(&rig.seat, &mut held.capture, &press, end, &mut || Ok(())).unwrap();
    let waited = press.posted_at.elapsed();
    assert!(waited >= PRESS_BOUND, "the wait ended early: {waited:?}");
    assert!(
        waited < PRESS_BOUND + Duration::from_millis(40),
        "{waited:?}"
    );
    button::start_recording(&rig.seat.connection);
    let first = rig.count_ups();
    let released = rig.release(&mut held);
    assert!(first.load(Ordering::Acquire), "no up was sent at the bound");
    // Today's reply: the release is unverified, reported as an unknown outcome.
    assert_eq!(released.err(), Some(input::UNAVAILABLE));
    let second = rig.count_ups();
    assert_eq!(held.release(), HeldStateDisposition::Unknown);
    let trace = button::finish_recording(&rig.seat.connection);
    assert_eq!(trace.grabs.len(), 1, "a second release transaction ran");
    assert!(!second.load(Ordering::Acquire), "a second up was sent");
    assert_eq!(owner.finish().len(), 1);
    assert!(rig.all_up());
}

#[test]
#[ignore = "ci: x11 noreset"]
fn native_x11_cancel_during_replay_wait_releases_once() {
    let rig = rig();
    let owner = SyncGrabOwner::open(
        &rig.display,
        rig.target.window,
        vec![(Duration::from_millis(400), ASYNC_POINTER)],
    );
    let (mut held, press) = rig.press();
    let end = wait_end(&press, None);
    let cancel_at = press.posted_at + Duration::from_millis(60);
    let waited = await_press_replay(&rig.seat, &mut held.capture, &press, end, &mut || {
        if Instant::now() >= cancel_at {
            Err("cancelled")
        } else {
            Ok(())
        }
    });
    assert_eq!(waited, Err("cancelled"));
    assert!(press.posted_at.elapsed() < PRESS_BOUND);
    let debt = held.debt.as_ref().unwrap();
    assert!(debt.is_owed() && !debt.allowance_spent());
    // The caller's held-button cleanup sends the owed release.
    button::start_recording(&rig.seat.connection);
    let first = rig.count_ups();
    held.release();
    assert!(first.load(Ordering::Acquire), "the cleanup sent no up");
    let second = rig.count_ups();
    drop(held);
    let trace = button::finish_recording(&rig.seat.connection);
    assert_eq!(trace.grabs.len(), 1, "a second release transaction ran");
    assert!(!second.load(Ordering::Acquire), "a second up was sent");
    assert_eq!(owner.finish().len(), 1);
    assert!(rig.all_up());
}

#[test]
#[ignore = "ci: x11 noreset"]
fn native_x11_sync_grab_release_keeps_the_replay_wait_going() {
    let rig = rig();
    let owner = SyncGrabOwner::open(
        &rig.display,
        rig.target.window,
        vec![
            (Duration::from_millis(20), SYNC_POINTER),
            (Duration::from_millis(120), ASYNC_POINTER),
        ],
    );
    let (mut held, press) = rig.press();
    let end = wait_end(&press, None);
    await_press_replay(&rig.seat, &mut held.capture, &press, end, &mut || Ok(())).unwrap();
    let waited = press.posted_at.elapsed();
    assert!(
        waited >= Duration::from_millis(120),
        "the wait ended on the sync release: {waited:?}"
    );
    assert!(waited < PRESS_BOUND, "{waited:?}");
    assert!(
        rig.release(&mut held).is_ok(),
        "the first drain had no release echo"
    );
    assert_eq!(owner.finish().len(), 2);
    assert!(rig.seat.is_live());
    assert!(rig.all_up());
}

#[test]
#[ignore = "ci: x11 noreset"]
fn native_x11_late_release_echo_keeps_the_seat() {
    let rig = rig();
    // The owner replays after the release is posted, within the late drain.
    let owner = SyncGrabOwner::open(
        &rig.display,
        rig.target.window,
        vec![(Duration::from_millis(40), REPLAY_POINTER)],
    );
    let (mut held, _) = rig.press();
    let kept = late_release::late_release_seats_kept();
    late_release::take_last_button_read();
    let released = rig.release(&mut held);
    // The reply stays unverified; only the seat survives.
    assert_eq!(released.err(), Some(input::UNAVAILABLE));
    assert!(rig.seat.is_live(), "a late exact echo retired the seat");
    assert_eq!(late_release::late_release_seats_kept(), kept + 1);
    assert_eq!(late_release::take_last_button_read(), Some(true));
    assert_eq!(owner.finish().len(), 1);
    assert_eq!(held.release(), HeldStateDisposition::NoneHeld);
    assert!(rig.all_up());
    // The seat keeps working for the next click.
    rig.seat.marker().unwrap();
}

#[test]
#[ignore = "ci: x11 noreset"]
fn native_x11_late_release_with_button_still_down_retires_the_seat() {
    let rig = rig();
    let owner = SyncGrabOwner::open(
        &rig.display,
        rig.target.window,
        vec![(Duration::from_millis(40), REPLAY_POINTER)],
    );
    let (mut held, _) = rig.press();
    let kept = late_release::late_release_seats_kept();
    late_release::take_last_button_read();
    late_release::override_next_late_release_button_mask(vec![1 << LEFT]);

    let released = rig.release(&mut held);
    assert_eq!(released.err(), Some(input::UNAVAILABLE));
    // The mask is only queried after the drain accepts the exact late up.
    assert_eq!(late_release::take_last_button_read(), Some(false));
    assert!(
        !rig.seat.is_live(),
        "a late up with the button still down kept the seat live"
    );
    assert_eq!(late_release::late_release_seats_kept(), kept);
    assert_eq!(owner.finish().len(), 1);
    assert!(rig.all_up());
}

/// Something that must keep today's rule during the late drain.
#[derive(Clone, Copy)]
enum Interference {
    /// Another client's XTEST motion, posted while the pointer is frozen,
    /// so it is queued before our up.
    QueuedXtestMotion,
    /// A press and release from another master's own device, which the
    /// freeze does not hold.
    ForeignDevice,
    /// A new master device appears.
    DeviceChange,
}

fn late_release_with(interference: Interference) {
    let display = std::env::var("CK_X11_POINTER_DISPLAY").unwrap();
    let authority = std::env::var_os("XAUTHORITY").unwrap();
    let server = x11::ProvenX11Server::for_fixture(&display, Some(authority.as_ref())).unwrap();
    // xvfb-run can hand off the display before the first full connection
    // succeeds. Wait for a usable connection before preparing the devices.
    let ready_by = Instant::now() + Duration::from_secs(2);
    let other = loop {
        match x11::Connection::open_proven(&server) {
            Ok(connection) => break connection,
            Err(error) if Instant::now() >= ready_by => {
                panic!("Xvfb did not accept the fixture connection: {error:?}");
            }
            Err(_) => std::thread::sleep(Duration::from_millis(20)),
        }
    };
    // A new master is a hierarchy change, which retires an open seat. Add it
    // before the seat opens, so only its device's input meets the late drain.
    let added =
        matches!(interference, Interference::ForeignDevice).then(|| button::second_pointer(&other));
    let rig = rig();
    let owner = SyncGrabOwner::open(
        &rig.display,
        rig.target.window,
        vec![(Duration::from_millis(60), REPLAY_POINTER)],
    );
    let (mut held, pressed) = rig.press();
    if matches!(interference, Interference::QueuedXtestMotion) {
        other.post_pointer_motion((47, 47)).unwrap();
    }
    let kept = late_release::late_release_seats_kept();
    let released_after = pressed.posted_at.elapsed();
    let (during, changed) = std::thread::scope(|scope| {
        let interfere = scope.spawn(|| {
            std::thread::sleep(Duration::from_millis(25));
            match interference {
                Interference::QueuedXtestMotion => None,
                Interference::ForeignDevice => {
                    other.post_pointer_button(LEFT, true).unwrap();
                    other.post_pointer_button(LEFT, false).unwrap();
                    None
                }
                Interference::DeviceChange => Some(button::second_pointer(&other)),
            }
        });
        let released = rig.release(&mut held);
        (released, interfere.join().unwrap())
    });
    // The grab ends 60 ms after the press. A release that starts later than that meets
    // no freeze, so the time tells a slow machine from a wrong answer.
    assert_eq!(
        during.err(),
        Some(input::UNAVAILABLE),
        "released {released_after:?} after the press"
    );
    assert!(
        !rig.seat.is_live(),
        "the late drain kept a seat it cannot trust"
    );
    assert_eq!(late_release::late_release_seats_kept(), kept);
    owner.finish();
    drop(held);
    for master in added.into_iter().chain(changed) {
        button::remove_master(&other, master);
    }
}

#[test]
#[ignore = "ci: x11 noreset"]
fn native_x11_late_release_after_queued_xtest_motion_retires_the_seat() {
    late_release_with(Interference::QueuedXtestMotion);
}

#[test]
#[ignore = "ci: x11 noreset"]
fn native_x11_late_release_after_foreign_device_input_retires_the_seat() {
    late_release_with(Interference::ForeignDevice);
}

#[test]
#[ignore = "ci: x11 noreset"]
fn native_x11_late_release_after_device_change_retires_the_seat() {
    late_release_with(Interference::DeviceChange);
}

/// The first-drain release echo rate behind a real window manager, for one
/// click per prepared trial. A harness prepares each trial (the target
/// unfocused, the pointer over it) and names the target on `CK_REPLAY_READY`
/// as `ready <xid>`, or ends with `end`; this test answers `next` on
/// `CK_REPLAY_NEXT`. As in the replay measurements, the release follows the
/// first recorded grab-release request rather than the usual 50 ms post
/// spacing: that stands in for a window manager whose replay lands just
/// before the spacing ends.
#[test]
#[ignore = "ci: x11 window-manager"]
fn native_x11_first_drain_release_measurement() {
    use std::io::{BufRead as _, Write as _};

    let display = std::env::var("DISPLAY").unwrap();
    let server = x11::ProvenX11Server::for_fixture(&display, None).unwrap();
    let ready = std::io::BufReader::new(
        std::fs::File::open(std::env::var("CK_REPLAY_READY").unwrap()).unwrap(),
    );
    let mut next = std::fs::OpenOptions::new()
        .write(true)
        .open(std::env::var("CK_REPLAY_NEXT").unwrap())
        .unwrap();
    let mut seat = Arc::new(Seat::open_proven(&server).unwrap());
    let (mut first, mut kept, mut retired) = (0, 0, 0);
    for line in ready.lines() {
        let line = line.unwrap();
        let Some(target) = line.strip_prefix("ready 0x") else {
            break;
        };
        let target = u32::from_str_radix(target, 16).unwrap();
        if !seat.is_live() {
            seat = Arc::new(Seat::open_proven(&server).unwrap());
        }
        let x = &seat.connection;
        let recorder = x.button_recorder().unwrap();
        let window = Arc::new(seat.record(target).unwrap());
        let pointer_press = PointerPress::new(window.clone(), window).unwrap();
        let approved_client = pointer_press.approved_client;
        let sample = seat.sample().unwrap();
        let mut held = Held {
            seat: &seat,
            press: Some((LEFT, pointer_press)),
            debt: None,
            capture: Some(recorder.start(x).unwrap()),
            deadline: None,
        };
        let posted_at = Instant::now();
        let down = seat
            .post_pointer(
                Event::Button(LEFT, true),
                sample.inputs,
                Some(x.prepare_pointer_press(LEFT)),
                &mut held.debt,
                &mut held.capture,
                || Ok(()),
            )
            .unwrap()
            .unwrap();
        let capture = held.capture.as_mut().unwrap();
        let until = posted_at + Duration::from_millis(50);
        while Instant::now() < until
            && !capture
                .records()
                .iter()
                .any(|record| matches!(record, Recorded::Allow(_)))
        {
            capture.read_before(Instant::now() + SLICE).unwrap();
        }
        let first_allow_ms = posted_at.elapsed().as_secs_f64() * 1000.0;
        let press = Press {
            time: down.button_time,
            approved_client,
            posted_at,
        };
        let kept_before = late_release::late_release_seats_kept();
        await_press_replay(
            &seat,
            &mut held.capture,
            &press,
            wait_end(&press, None),
            &mut || Ok(()),
        )
        .unwrap();
        let release_ms = posted_at.elapsed().as_secs_f64() * 1000.0;
        let inputs = seat
            .sample()
            .map(|sample| sample.inputs)
            .unwrap_or(sample.inputs);
        let released = seat
            .post_pointer(
                Event::Button(LEFT, false),
                inputs,
                None,
                &mut held.debt,
                &mut held.capture,
                || Ok(()),
            )
            .unwrap();
        let row = if released.is_ok() {
            first += 1;
            "first_drain"
        } else if seat.is_live() && late_release::late_release_seats_kept() == kept_before + 1 {
            kept += 1;
            "late_drain_kept_seat"
        } else {
            retired += 1;
            "seat_retired"
        };
        drop(held);
        println!("trial\t{target:#x}\t{first_allow_ms:.2}\t{release_ms:.2}\t{row}");
        std::thread::sleep(Duration::from_millis(60));
        writeln!(next, "next").unwrap();
    }
    println!("summary\tfirst_drain={first}\tlate_drain_kept_seat={kept}\tseat_retired={retired}");
}
