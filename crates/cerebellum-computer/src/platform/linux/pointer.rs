//! X11 takeover posts are seat-wide. Window and accessibility checks authorize
//! each destination, not just the application or the first point in a gesture.

use std::sync::Arc;
use std::time::{Duration, Instant};

use cerebellum_linux::identity::Refusal::ImageReplacedSinceLaunch;
use cerebellum_linux::x11::{self, Connection, Rect, WindowFacts};

use super::input::{self, bracket, PointerPress, Seat, PERSON};
use super::{atspi, tree, Error, Object, Open, Source};
use crate::dispatch::{BracketReport, CutoffGate};
use crate::platform::process_event::SequencePostFailure;
use crate::platform::{
    GlobalPointerGuard, GlobalScrollGuard, HeldStateDisposition, ProcessGrant, SyntheticAction,
    SyntheticPoint, SyntheticScrollAxis, SyntheticScrollUnit,
};

pub const UNVERIFIABLE: &str = "pointer_target_unverifiable";
pub const NOT_FRONTMOST: &str = "target_focus_mismatch";
pub const RELEASE_OUTCOME_UNKNOWN: &str = "dispatch_outcome_unknown";

/// Why an app that failed its identity check gets no pointer input. Only an
/// update of the running app keeps its own reason: the person can end it by
/// opening the app again.
pub fn target_refusal(reason: &'static str) -> &'static str {
    if reason == ImageReplacedSinceLaunch.reason() {
        reason
    } else {
        UNVERIFIABLE
    }
}

const LEFT: u8 = 1;
const SHOWING: usize = 25;
type Point = (i16, i16);

mod replay;

impl Source {
    fn pointer_floor(
        &self,
        target: &bracket::Target<'_>,
        rect: Rect,
        point: Point,
        deadline: Instant,
    ) -> Result<Option<OuterFrame>, &'static str> {
        let open = self.open(target.grant, deadline).map_err(target_refusal)?;
        let point = (i32::from(point.0), i32::from(point.1));
        let bus = &open.live.bus;
        let (mut current, matched_frame) = match_window(
            &open,
            &target.seat.connection,
            target.window.id,
            target.grant.pid,
            rect,
            deadline,
        )?;
        let peer = current.peer.clone();
        atspi::bounded(deadline, async {
            let mut seen = std::collections::HashSet::new();
            for _ in 0..64 {
                if current.peer != peer || !seen.insert(current.clone()) {
                    return Err(Error::Unreadable);
                }
                if tree::password(&bus.role(&current).await?)
                    || tree::payment(&bus.attributes(&current).await?)
                {
                    return Err(Error::Unreadable);
                }
                match bus.accessible_at_screen_point(&current, point).await? {
                    Some(child) if child != current => {
                        if child.peer != peer
                            || bus.parent(&child).await?.as_ref() != Some(&current)
                        {
                            return Err(Error::Unreadable);
                        }
                        current = child;
                    }
                    _ => {
                        // A container that cannot name its child at the point
                        // does not establish that the point is safe.
                        for child in bus.children(&current).await? {
                            let child = child.ok_or(Error::Unreadable)?;
                            if child.peer != peer {
                                return Err(Error::Unreadable);
                            }
                            if tree::state(&bus.state(&child).await?, SHOWING)
                                .ok_or(Error::Unreadable)?
                            {
                                let (x, y, width, height) = bus.screen_extents(&child).await?;
                                let contains = point
                                    .0
                                    .checked_sub(x)
                                    .is_some_and(|dx| (0..width).contains(&dx))
                                    && point
                                        .1
                                        .checked_sub(y)
                                        .is_some_and(|dy| (0..height).contains(&dy));
                                if width <= 0 || height <= 0 || contains {
                                    return Err(Error::Unreadable);
                                }
                            }
                        }
                        return Ok(());
                    }
                }
            }
            Err(Error::Unreadable)
        })
        .map_err(|_| UNVERIFIABLE)?;
        self.same_epoch(open.live.epoch).map_err(|_| UNVERIFIABLE)?;
        Ok(matched_frame)
    }
}

pub(super) fn match_window(
    open: &Open,
    x: &Connection,
    client: u32,
    pid: u32,
    rect: Rect,
    deadline: Instant,
) -> Result<(Object, Option<OuterFrame>), &'static str> {
    let extents = screen_extents(rect);
    let bus = &open.live.bus;
    let windows = atspi::bounded(deadline, async {
        let mut windows = Vec::new();
        for root in &open.roots {
            for child in bus.children(root).await? {
                let child = child.ok_or(Error::Unreadable)?;
                if child.peer != root.peer {
                    return Err(Error::Unreadable);
                }
                if tree::role(&bus.role(&child).await?) == "AXWindow"
                    && tree::state(&bus.state(&child).await?, SHOWING).ok_or(Error::Unreadable)?
                {
                    let geometry = bus.screen_extents(&child).await?;
                    windows.push((child, geometry));
                }
            }
        }
        Ok(windows)
    })
    .map_err(|_| UNVERIFIABLE)?;
    // GTK 3 can include the window manager's decorations. Only consider the
    // alternate geometry after proving the frame belongs to this client alone.
    let frame = if windows.iter().any(|(_, geometry)| *geometry != extents) {
        outer_frame_for(x, client, pid, rect)
    } else {
        None
    };
    let mut matches = windows.into_iter().filter_map(|(child, geometry)| {
        if geometry == extents {
            Some((child, None))
        } else {
            frame
                .filter(|frame| geometry == screen_extents(frame.rect))
                .map(|frame| (child, Some(frame)))
        }
    });
    let matched = matches.next().ok_or(UNVERIFIABLE)?;
    if matches.next().is_some() {
        return Err(UNVERIFIABLE);
    }
    Ok(matched)
}

fn screen_extents(rect: Rect) -> (i32, i32, i32, i32) {
    (
        rect.x,
        rect.y,
        i32::from(rect.width),
        i32::from(rect.height),
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct OuterFrame {
    id: u32,
    owner: u32,
    rect: Rect,
}

struct FrameEvidence {
    frame: OuterFrame,
    parent: u32,
    direct_client: bool,
    facts: WindowFacts,
    managed_clients: Vec<u32>,
}

impl FrameEvidence {
    fn bind(
        &self,
        client: u32,
        root: u32,
        target_pid: u32,
        client_rect: Rect,
    ) -> Option<OuterFrame> {
        let rect = self.frame.rect;
        (self.frame.id != client
            && self.frame.id != root
            && self.frame.owner != target_pid
            && self.parent == root
            && self.direct_client
            && self.facts.input_output
            && self.facts.viewable
            && !self.facts.override_redirect
            && self.managed_clients.as_slice() == [client]
            && rect.x <= client_rect.x
            && rect.y <= client_rect.y
            && rect.x + i32::from(rect.width) >= client_rect.x + i32::from(client_rect.width)
            && rect.y + i32::from(rect.height) >= client_rect.y + i32::from(client_rect.height))
        .then_some(self.frame)
    }
}

fn outer_frame(target: &bracket::Target<'_>, client_rect: Rect) -> Option<OuterFrame> {
    outer_frame_for(
        &target.seat.connection,
        target.window.id,
        target.grant.pid,
        client_rect,
    )
}

fn outer_frame_for(x: &Connection, client: u32, pid: u32, client_rect: Rect) -> Option<OuterFrame> {
    let root = x.root();
    let id = x.tree(client).ok()?.parent;
    if id == root || id == client {
        return None;
    }
    let tree = x.tree(id).ok()?;
    let facts = x.facts(id).ok()?;
    let owner = x.owner_pid(id).ok().flatten()?;
    let (left, top) = x.translate(id, root).ok()?;
    let mut managed_clients = Vec::new();
    for candidate in x.client_stack().ok()? {
        if input::ancestors(x, candidate).ok()?.contains(&id) {
            managed_clients.push(candidate);
        }
    }
    FrameEvidence {
        frame: OuterFrame {
            id,
            owner,
            rect: Rect {
                x: left,
                y: top,
                ..facts.rect
            },
        },
        parent: tree.parent,
        direct_client: tree.children.contains(&client),
        facts,
        managed_clients,
    }
    .bind(client, root, pid, client_rect)
}

/// Geometry for the probe's already-owned X11 window and its optional decoration frame.
#[cfg(feature = "desk-probe")]
#[derive(Debug)]
pub struct DeskProbeWindowExtents {
    client: Rect,
    frame: Option<OuterFrame>,
}

#[cfg(feature = "desk-probe")]
impl DeskProbeWindowExtents {
    pub fn read(x: &Connection, client: u32, pid: u32) -> Result<Self, x11::Error> {
        let facts = x.facts(client)?;
        if !facts.viewable
            || !facts.input_output
            || facts.override_redirect
            || x.owner_pid(client)? != Some(pid)
        {
            return Err(x11::Error::Unreadable);
        }
        let (left, top) = x.translate(client, x.root())?;
        let rect = Rect {
            x: left,
            y: top,
            ..facts.rect
        };
        Ok(Self {
            client: rect,
            frame: outer_frame_for(x, client, pid, rect),
        })
    }

    /// Apply the pointer destination's role, visibility, and exact extents rules to one child.
    pub fn match_child(
        &self,
        role: &(u32, String),
        states: Option<&[u32]>,
        extents: Option<(i32, i32, i32, i32)>,
    ) -> Result<Option<&'static str>, x11::Error> {
        if tree::role(role) != "AXWindow" {
            return Ok(None);
        }
        if !states
            .and_then(|bits| tree::state(bits, SHOWING))
            .ok_or(x11::Error::Unreadable)?
        {
            return Ok(None);
        }
        let extents = extents.ok_or(x11::Error::Unreadable)?;
        if extents == screen_extents(self.client) {
            Ok(Some("client"))
        } else if self
            .frame
            .is_some_and(|frame| extents == screen_extents(frame.rect))
        {
            Ok(Some("decoration_frame"))
        } else {
            Ok(None)
        }
    }
}

pub fn active_client(x: &Connection, grant: &ProcessGrant) -> Result<u32, &'static str> {
    let id = x
        .active_window()
        .map_err(|_| NOT_FRONTMOST)?
        .ok_or(NOT_FRONTMOST)?;
    if input::active(x, id, grant).unwrap_or(false) {
        Ok(id)
    } else {
        Err(NOT_FRONTMOST)
    }
}

pub fn scroll_client(x: &Connection, grant: &ProcessGrant) -> Result<u32, &'static str> {
    let point = x.pointer_position().map_err(|_| UNVERIFIABLE)?;
    let leaf = x.window_at(point).map_err(|_| UNVERIFIABLE)?;
    let stack = x.client_stack().map_err(|_| UNVERIFIABLE)?;
    let client = input::ancestors(x, leaf)
        .map_err(|_| UNVERIFIABLE)?
        .into_iter()
        .find(|id| stack.contains(id))
        .ok_or(UNVERIFIABLE)?;
    contained(x, client, grant, point)?;
    Ok(client)
}

pub fn client_geometry(
    x: &Connection,
    id: u32,
    grant: &ProcessGrant,
) -> Result<Rect, &'static str> {
    let facts = x.facts(id).map_err(|_| UNVERIFIABLE)?;
    if !facts.viewable
        || !facts.input_output
        || facts.override_redirect
        || x.window_generation(id).ok()
            != Some((
                grant.pid,
                super::kernel_generation(&grant.process_generation_evidence),
            ))
    {
        return Err(UNVERIFIABLE);
    }
    let (x, y) = x.translate(id, x.root()).map_err(|_| UNVERIFIABLE)?;
    Ok(Rect {
        x,
        y,
        width: facts.rect.width,
        height: facts.rect.height,
    })
}

fn contained(
    x: &Connection,
    client: u32,
    grant: &ProcessGrant,
    point: Point,
) -> Result<(Rect, u32), &'static str> {
    let rect = client_geometry(x, client, grant)?;
    let (px, py) = (i32::from(point.0), i32::from(point.1));
    if px < rect.x
        || py < rect.y
        || px >= rect.x + rect.width as i32
        || py >= rect.y + rect.height as i32
    {
        return Err(UNVERIFIABLE);
    }
    let leaf = x.window_at(point).map_err(|_| UNVERIFIABLE)?;
    if x.window_generation(leaf).ok()
        != Some((
            grant.pid,
            super::kernel_generation(&grant.process_generation_evidence),
        ))
        || !input::ancestors(x, leaf).is_ok_and(|chain| chain.contains(&client))
    {
        return Err(UNVERIFIABLE);
    }
    Ok((rect, leaf))
}

#[derive(Clone, Copy)]
pub(super) enum Event {
    Motion(Point),
    Button(u8, bool),
}

pub struct Gesture {
    steps: Vec<(Point, Event)>,
    interval: Duration,
}

fn integer_point(point: SyntheticPoint) -> Result<Point, &'static str> {
    let axis = |value: f64| {
        let rounded = value.floor();
        if (0.0..=f64::from(i16::MAX)).contains(&rounded) {
            Ok(rounded as i16)
        } else {
            Err(UNVERIFIABLE)
        }
    };
    Ok((axis(point.x)?, axis(point.y)?))
}

impl Gesture {
    pub fn plan(
        seat: &Seat,
        action: &SyntheticAction,
        interval: Duration,
    ) -> Result<Self, &'static str> {
        let mut steps = Vec::new();
        let motion = |point| (point, Event::Motion(point));
        let button = |point, code, down| (point, Event::Button(code, down));
        match *action {
            SyntheticAction::MovePointer { point } => steps.push(motion(integer_point(point)?)),
            SyntheticAction::ClickPointer { point } => {
                let point = integer_point(point)?;
                steps.extend([
                    motion(point),
                    button(point, LEFT, true),
                    button(point, LEFT, false),
                ]);
            }
            SyntheticAction::DragPointer { from, to } => {
                let from = integer_point(from)?;
                let to = integer_point(to)?;
                let middle = (i16::midpoint(from.0, to.0), i16::midpoint(from.1, to.1));
                steps.extend([motion(from), button(from, LEFT, true)]);
                if middle != from && middle != to {
                    steps.push(motion(middle));
                }
                steps.extend([motion(to), button(to, LEFT, false)]);
            }
            SyntheticAction::Scroll {
                unit: SyntheticScrollUnit::Line,
                delta,
                axis,
            } if (1..=100).contains(&delta.unsigned_abs()) => {
                let point = seat
                    .connection
                    .pointer_position()
                    .map_err(|_| UNVERIFIABLE)?;
                let code = match (axis, delta > 0) {
                    (SyntheticScrollAxis::Vertical, false) => 4,
                    (SyntheticScrollAxis::Vertical, true) => 5,
                    (SyntheticScrollAxis::Horizontal, false) => 6,
                    (SyntheticScrollAxis::Horizontal, true) => 7,
                };
                for _ in 0..delta.unsigned_abs() {
                    steps.extend([button(point, code, true), button(point, code, false)]);
                }
            }
            _ => return Err(UNVERIFIABLE),
        }
        Ok(Self { steps, interval })
    }
}

pub struct Posting<'a> {
    pub gesture: Gesture,
    pub source: &'a Source,
    pub pointer_guard: Option<GlobalPointerGuard>,
    pub scroll_guard: Option<GlobalScrollGuard>,
}

impl Posting<'_> {
    pub fn active(
        self,
        target: &bracket::Target<'_>,
        stopped: &dyn Fn() -> bool,
    ) -> Result<BracketReport, SequencePostFailure> {
        let mut report = bracket::report(None);
        self.run(target, stopped, None, &mut report)?;
        Ok(report)
    }

    pub(super) fn run(
        self,
        target: &bracket::Target<'_>,
        stopped: &dyn Fn() -> bool,
        cutoff: Option<&CutoffGate>,
        report: &mut BracketReport,
    ) -> Result<(), SequencePostFailure> {
        let seat = target.seat;
        let x = &seat.connection;
        let deadline = cutoff.and_then(CutoffGate::reserve_start);
        let operation_end = deadline.unwrap_or_else(x11::operation_deadline);
        let wire_scope = x11::bracket_scope(operation_end);
        let recorder = self
            .gesture
            .steps
            .iter()
            .any(|(_, event)| matches!(event, Event::Button(_, true)))
            .then(|| x.button_recorder());
        drop(wire_scope);
        let recorder = match recorder {
            Some(Ok(recorder)) => Some(recorder),
            Some(Err(x11::Error::SessionUnproven)) => {
                if let Some(gate) = cutoff {
                    gate.all_released();
                }
                return Err(bracket::failure(
                    "no_supported_session",
                    report.posts_returned,
                    HeldStateDisposition::NoneHeld,
                ));
            }
            _ => None,
        };
        let mut held = Held {
            seat,
            press: None,
            debt: None,
            capture: None,
            deadline: cutoff.and_then(CutoffGate::deadline),
        };
        let mut press_time = None;
        let mut press_posted_at = None;
        let mut last_post: Option<Instant> = None;
        let stop = || {
            if stopped() {
                Err("cancelled")
            } else if cutoff.is_some_and(CutoffGate::closed) {
                Err("fronting_bound_exceeded")
            } else {
                Ok(())
            }
        };
        let result = (|| {
            let _wire = x11::bracket_scope(operation_end);
            stop()?;
            // A single catcher cannot contain motion to a different X root.
            if x.root_screen_count() != 1
                && self
                    .gesture
                    .steps
                    .iter()
                    .any(|(_, event)| matches!(event, Event::Button(_, true)))
            {
                return Err(UNVERIFIABLE);
            }
            let baseline = bracket::observe_idle(seat)?;
            let person = || {
                if seat.sample()?.inputs != baseline.inputs {
                    Err(PERSON)
                } else {
                    Ok(())
                }
            };
            let id = target.window.id;
            let check = |point, event, holding, started: bool| {
                stop()?;
                person()?;
                target.check().map_err(|_| UNVERIFIABLE)?;
                if !target.active().unwrap_or(false) {
                    return Err(if !started && self.pointer_guard.is_none() {
                        NOT_FRONTMOST
                    } else {
                        UNVERIFIABLE
                    });
                }
                let deadline = cutoff
                    .and_then(CutoffGate::reserve_start)
                    .unwrap_or_else(|| Instant::now() + super::QUERY_LIMIT);
                if let Some(guard) = &self.pointer_guard {
                    (guard.0)(deadline).map_err(|_| UNVERIFIABLE)?;
                }
                if let Some(guard) = &self.scroll_guard {
                    (guard.0)().map_err(|_| UNVERIFIABLE)?;
                }
                stop()?;
                let (rect, _) = contained(x, id, target.grant, point)?;
                let matched_frame = self.source.pointer_floor(target, rect, point, deadline)?;
                stop()?;
                if !target.window.current()
                    || !target.active().unwrap_or(false)
                    || matched_frame
                        .is_some_and(|matched| outer_frame(target, rect) != Some(matched))
                {
                    return Err(UNVERIFIABLE);
                }
                let (latest_rect, leaf) = contained(x, id, target.grant, point)?;
                if latest_rect != rect
                    || !buttons_match(seat, holding)?
                    || matches!(event, Event::Button(..))
                        && x.pointer_position().ok() != Some(point)
                {
                    return Err(UNVERIFIABLE);
                }
                stop()?;
                Ok(leaf)
            };
            // Check the drag's destination before starting a gesture as well
            // as when we reach it: a known unsafe end never gets a press.
            if let Some(&(point, Event::Button(LEFT, false))) = self.gesture.steps.last() {
                check(point, Event::Motion(point), None, false)?;
            }
            for (point, event) in self.gesture.steps {
                if let Some(last) = last_post {
                    while last.elapsed() < self.gesture.interval {
                        stop()?;
                        person()?;
                        std::thread::sleep(
                            Duration::from_millis(2)
                                .min(self.gesture.interval.saturating_sub(last.elapsed())),
                        );
                    }
                }
                let prepared = match event {
                    Event::Button(button, true) => {
                        stop()?;
                        Some(x.prepare_pointer_press(button))
                    }
                    _ => None,
                };
                if let (Event::Button(_, false), Some(posted_at)) = (event, press_posted_at) {
                    // A window manager's synchronous grab may still hold the
                    // press. Wait for its replay before the release, without
                    // a server grab, so the release does not queue behind
                    // the frozen pointer. The checks below then run on the
                    // state after the wait.
                    let press = replay::Press {
                        time: press_time,
                        approved_client: held
                            .press
                            .as_ref()
                            .and_then(|(_, press)| press.approved_client),
                        posted_at,
                    };
                    let end = replay::wait_end(&press, cutoff.and_then(CutoffGate::reserve_start));
                    replay::await_press_replay(seat, &mut held.capture, &press, end, &mut || {
                        stop()?;
                        person()
                    })?;
                }
                let leaf = check(point, event, held.button(), report.posts_returned != 0)?;
                if matches!(event, Event::Motion(_)) && x.pointer_position().ok() == Some(point) {
                    continue;
                }
                let down = matches!(event, Event::Button(_, true));
                let new_press = if down {
                    let leaf = if leaf == id {
                        target.window.clone()
                    } else {
                        let record = seat.record(leaf).map_err(|_| UNVERIFIABLE)?;
                        if !record.matches(target.grant) {
                            return Err(UNVERIFIABLE);
                        }
                        Arc::new(record)
                    };
                    Some(PointerPress::new(target.window.clone(), leaf).map_err(|_| UNVERIFIABLE)?)
                } else {
                    None
                };
                let up = matches!(event, Event::Button(_, false));
                let release = held
                    .press
                    .as_ref()
                    .filter(|_| up)
                    .map(|(_, press)| press.clone());
                if down {
                    held.capture = recorder
                        .as_ref()
                        .and_then(|recorder| recorder.start(x).ok());
                }
                let posting_at = Instant::now();
                let observed = seat.post_pointer(
                    event,
                    baseline.inputs,
                    prepared,
                    &mut held.debt,
                    &mut held.capture,
                    || {
                        stop()?;
                        if cutoff.is_some_and(|gate| !gate.begin_post(down)) {
                            return Err("fronting_bound_exceeded");
                        }
                        if let (Event::Button(button, true), Some(press)) = (event, &new_press) {
                            held.press = Some((button, press.clone()));
                        }
                        Ok(())
                    },
                )?;
                last_post = Some(Instant::now());
                if down {
                    press_posted_at = Some(posting_at);
                }
                report.posts_returned += 1;
                report.generation_verifications += 1;
                if up {
                    if buttons_match(seat, None) == Ok(true) {
                        held.press = None;
                        held.debt = None;
                    } else {
                        return Err(
                            if observed.as_ref().is_ok_and(|event| event.caught_release) {
                                UNVERIFIABLE
                            } else {
                                RELEASE_OUTCOME_UNKNOWN
                            },
                        );
                    }
                }
                if held.press.is_none() {
                    if let Some(gate) = cutoff {
                        gate.all_released();
                    }
                }
                let observed =
                    observed.map_err(|reason| if up { RELEASE_OUTCOME_UNKNOWN } else { reason })?;
                match event {
                    Event::Button(_, true) => press_time = observed.button_time,
                    Event::Button(button, false) => {
                        if observed.caught_release {
                            return Err(UNVERIFIABLE);
                        }
                        let deliveries = held
                            .capture
                            .take()
                            .and_then(|capture| capture.deliveries().ok());
                        if !approved_press_recipient(
                            release.and_then(|press| press.approved_client),
                            x.root(),
                            button,
                            press_time,
                            &observed,
                            deliveries.as_deref(),
                        ) {
                            return Err(RELEASE_OUTCOME_UNKNOWN);
                        }
                    }
                    Event::Motion(_) => {}
                }
                person()?;
                if matches!(event, Event::Motion(_)) && x.pointer_position().ok() != Some(point) {
                    return Err(UNVERIFIABLE);
                }
            }
            report.units_posted = 1;
            Ok(())
        })();
        result.map_err(|reason| {
            let disposition = held.release();
            if disposition != HeldStateDisposition::Unknown {
                if let Some(gate) = cutoff {
                    gate.all_released();
                }
            }
            // Keep the original refusal even if the paired cleanup release
            // was diverted to our own window.
            bracket::failure(reason, report.posts_returned, disposition)
        })
    }
}

fn approved_press_recipient(
    approved_client: Option<u32>,
    root: u32,
    button: u8,
    down_time: Option<u32>,
    release: &super::input::Observation,
    deliveries: Option<&[cerebellum_linux::x11::ButtonDelivery]>,
) -> bool {
    let (Some([down, up]), Some(catcher)) = (deliveries, release.catcher) else {
        return false;
    };
    // The full-root catcher was under the pointer when the up was injected.
    // Delivery elsewhere to the approved client is evidence of grab routing,
    // not an assumption that the leaf under the original point got the press.
    !release.caught_release
        && up.event != catcher
        && Some(down.recipient) == approved_client
        && down.recipient == up.recipient
        && down.root == root
        && up.root == root
        && down.detail == button
        && up.detail == button
        && down.down
        && !up.down
        && Some(down.time) == down_time
        && Some(up.time) == release.button_time
}

fn buttons_match(seat: &Seat, held: Option<u8>) -> Result<bool, &'static str> {
    let mut mask = seat.pointer_buttons()?;
    if let Some(button) = held {
        let index = usize::from(button) / 32;
        let bit = 1_u32 << (button % 32);
        let word = mask.get_mut(index).ok_or(UNVERIFIABLE)?;
        if *word & bit == 0 {
            return Ok(false);
        }
        *word &= !bit;
    }
    Ok(mask.iter().all(|&word| word == 0))
}

struct Held<'a> {
    seat: &'a Seat,
    press: Option<(u8, PointerPress)>,
    debt: Option<x11::PointerRelease<'a>>,
    capture: Option<cerebellum_linux::x11::ButtonCapture<'a>>,
    deadline: Option<Instant>,
}

impl Held<'_> {
    fn button(&self) -> Option<u8> {
        self.press.as_ref().map(|(button, _)| *button)
    }

    fn release(&mut self) -> HeldStateDisposition {
        let Some((_, press)) = self.press.take() else {
            return HeldStateDisposition::NoneHeld;
        };
        let Some(mut debt) = self.debt.take() else {
            return HeldStateDisposition::NoneHeld;
        };
        // A queued down may not show in the button mask yet. Send its up
        // if no release transaction began; otherwise read before trying I/O.
        let posted = !debt.allowance_spent()
            && press
                .release_with_capture(&mut debt, &mut self.capture, self.deadline)
                .is_ok();
        if !debt.allowance_spent() || self.deadline.is_some_and(|end| Instant::now() >= end) {
            return HeldStateDisposition::Unknown;
        }
        let verify = self
            .deadline
            .map_or_else(x11::operation_scope, x11::bracket_scope);
        let x = &self.seat.connection;
        let Ok(masters) = x.all_master_pointer_buttons() else {
            return HeldStateDisposition::Unknown;
        };
        drop(verify);
        if masters
            .iter()
            .all(|(_, mask)| mask.iter().all(|&word| word == 0))
        {
            return if posted {
                HeldStateDisposition::Released { posts_returned: 1 }
            } else {
                HeldStateDisposition::NoneHeld
            };
        }
        let button = debt.button();
        let index = usize::from(button) / 32;
        let bit = 1_u32 << (button % 32);
        if debt.is_owed()
            && debt.posting_master().is_some_and(|posting_master| {
                masters.iter().any(|(master, mask)| {
                    *master == posting_master && mask.get(index).is_some_and(|word| word & bit != 0)
                })
            })
        {
            // The first up was ambiguous and its button is still down on the
            // master the down went through. Send one uncontained up (no grab
            // or catcher) with the short I/O limit, and only while this
            // client's ClientPointer still routes core input to that master.
            let _tight = x11::tight_scope();
            let _ = x.post_owed_fallback_release(&debt);
        }
        HeldStateDisposition::Unknown
    }
}

impl Drop for Held<'_> {
    fn drop(&mut self) {
        self.release();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cerebellum_linux::x11::fixture::button;

    #[test]
    #[ignore = "ci: x11"]
    fn native_x11_ambiguous_up_proved_up_does_not_retry() {
        check_spent_release(true, true, false, false);
    }

    #[test]
    #[ignore = "ci: x11"]
    fn native_x11_ambiguous_up_proved_down_gets_only_an_uncontained_up() {
        check_spent_release(false, true, false, false);
    }

    #[test]
    #[ignore = "ci: x11"]
    fn native_x11_ambiguous_up_unreadable_does_not_retry() {
        check_spent_release(false, false, false, false);
    }

    #[test]
    #[ignore = "ci: x11"]
    fn native_x11_ambiguous_up_ignores_button_on_another_master() {
        check_spent_release(true, true, true, false);
    }

    #[test]
    #[ignore = "ci: x11"]
    fn native_x11_first_up_never_releases_through_a_changed_client_pointer() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let display = std::env::var("CK_X11_POINTER_DISPLAY").unwrap();
        let authority = std::env::var_os("XAUTHORITY").unwrap();
        let server = x11::ProvenX11Server::for_fixture(&display, Some(authority.as_ref())).unwrap();
        let other = x11::Connection::open_proven(&server).unwrap();
        let added = button::second_pointer(&other);
        let seat = Arc::new(Seat::open_proven(&server).unwrap());
        let x = &seat.connection;
        let peer = x.reopen_proven().unwrap();
        let owner = x11::fixture::keyboard::PeerWindow::open(&display, Some(x.root()));
        let target = Arc::new(seat.record(owner.window).unwrap());
        let press = PointerPress::new(target.clone(), target).unwrap();
        x.post_pointer_motion((45, 45)).unwrap();
        let anchor = button::client_pointer_anchor(x);
        let master = button::client_pointer(&peer, anchor).unwrap();
        assert_ne!(master, added);
        let sample = seat.sample().unwrap();
        let mut held = Held {
            seat: &seat,
            press: Some((LEFT, press)),
            debt: None,
            capture: None,
            deadline: None,
        };
        seat.post_pointer(
            Event::Button(LEFT, true),
            sample.inputs,
            Some(x.prepare_pointer_press(LEFT)),
            &mut held.debt,
            &mut held.capture,
            || Ok(()),
        )
        .unwrap()
        .unwrap();
        assert_eq!(owner.button_events(), [(owner.window, LEFT, true)]);
        assert_eq!(
            held.debt.as_ref().and_then(|debt| debt.posting_master()),
            Some(master)
        );
        let holding = || {
            let mut masters = peer
                .all_master_pointer_buttons()
                .unwrap()
                .into_iter()
                .filter(|(_, mask)| mask[0] & (1 << LEFT) != 0)
                .map(|(master, _)| master)
                .collect::<Vec<_>>();
            masters.sort_unstable();
            masters
        };
        // Another client holds the button on a second master, then moves
        // the seat client's ClientPointer there before the first up.
        other.post_pointer_button(LEFT, true).unwrap();
        button::set_client_pointer(&peer, anchor, added);
        assert_eq!(button::client_pointer(&peer, anchor), Some(added));
        let mut both = vec![master, added];
        both.sort_unstable();
        assert_eq!(holding(), both);
        // The other client's press is input the seat observes; start the up
        // from a sample taken after it.
        let sample = seat.sample().unwrap();

        button::start_recording(x);
        let sent = Arc::new(AtomicBool::new(false));
        let saw_up = sent.clone();
        button::before_next_button_release(x, move |_| saw_up.store(true, Ordering::Release));
        let posted = seat.post_pointer(
            Event::Button(LEFT, false),
            sample.inputs,
            None,
            &mut held.debt,
            &mut held.capture,
            || Ok(()),
        );
        assert_eq!(holding(), both, "the first up released a different master");
        assert_eq!(posted.err(), Some(RELEASE_OUTCOME_UNKNOWN));
        let outcome = held.release();
        let trace = button::finish_recording(x);
        assert_eq!(
            holding(),
            both,
            "ledger cleanup released a different master"
        );
        assert!(
            !sent.load(Ordering::Acquire),
            "an up was sent through the moved ClientPointer"
        );
        assert_eq!(
            trace.grabs.len(),
            1,
            "ledger reopened the release allowance"
        );
        assert_eq!(outcome, HeldStateDisposition::Unknown);

        // The test owns this private server and releases both holds itself.
        button::set_client_pointer(&peer, anchor, master);
        x.post_pointer_button(LEFT, false).unwrap();
        other.post_pointer_button(LEFT, false).unwrap();
        assert!(holding().is_empty());
    }

    #[test]
    #[ignore = "ci: x11"]
    fn native_x11_ambiguous_up_never_retries_through_a_changed_client_pointer() {
        check_spent_release(false, true, true, true);
    }

    fn check_spent_release(
        up_sent: bool,
        verification_open: bool,
        other_master: bool,
        changed_client_pointer: bool,
    ) {
        let display = std::env::var("CK_X11_POINTER_DISPLAY").unwrap();
        let authority = std::env::var_os("XAUTHORITY").unwrap();
        let server = x11::ProvenX11Server::for_fixture(&display, Some(authority.as_ref())).unwrap();
        let other = other_master.then(|| {
            let x = x11::Connection::open_proven(&server).unwrap();
            let master = button::second_pointer(&x);
            (x, master)
        });
        let seat = Arc::new(Seat::open_proven(&server).unwrap());
        let x = &seat.connection;
        let peer = x.reopen_proven().unwrap();
        let owner = x11::fixture::keyboard::PeerWindow::open(&display, Some(x.root()));
        let target = Arc::new(seat.record(owner.window).unwrap());
        let press = PointerPress::new(target.clone(), target).unwrap();
        x.post_pointer_motion((45, 45)).unwrap();
        let original = changed_client_pointer.then(|| {
            let anchor = button::client_pointer_anchor(x);
            let master = button::client_pointer(&peer, anchor).unwrap();
            (anchor, master)
        });
        let sample = seat.sample().unwrap();
        let mut held = Held {
            seat: &seat,
            press: Some((LEFT, press)),
            debt: None,
            capture: None,
            deadline: None,
        };
        seat.post_pointer(
            Event::Button(LEFT, true),
            sample.inputs,
            Some(x.prepare_pointer_press(LEFT)),
            &mut held.debt,
            &mut held.capture,
            || Ok(()),
        )
        .unwrap()
        .unwrap();
        assert_eq!(owner.button_events(), [(owner.window, LEFT, true)]);
        let all_up = || {
            peer.all_master_pointer_buttons()
                .unwrap()
                .iter()
                .all(|(_, mask)| mask.iter().all(|&word| word == 0))
        };
        assert!(!all_up());

        button::start_recording(x);
        if up_sent {
            button::lose_next_release_reply(x);
        } else {
            button::withhold_next_release(x);
        }
        let posted = seat.post_pointer(
            Event::Button(LEFT, false),
            sample.inputs,
            None,
            &mut held.debt,
            &mut held.capture,
            || Ok(()),
        );
        assert_eq!(posted.err(), Some(RELEASE_OUTCOME_UNKNOWN));
        assert_eq!(all_up(), up_sent);

        if let Some((x, other)) = &other {
            x.post_pointer_button(LEFT, true).unwrap();
            if let Some((anchor, _)) = original {
                button::set_client_pointer(&peer, anchor, *other);
                assert_eq!(button::client_pointer(&peer, anchor), Some(*other));
            }
            let buttons = peer.all_master_pointer_buttons().unwrap();
            assert!(buttons.len() >= 2);
            for (id, mask) in buttons {
                let expected_down =
                    id == *other || original.is_some_and(|(_, master)| id == master);
                assert_eq!(mask[0] & (1 << LEFT) != 0, expected_down, "master {id}");
            }
        }
        let before_retry = peer.all_master_pointer_buttons().unwrap();

        if !verification_open {
            held.deadline = Some(Instant::now());
        }
        use std::sync::atomic::{AtomicBool, Ordering};
        let retried = Arc::new(AtomicBool::new(false));
        let saw_retry = retried.clone();
        button::before_next_button_release(x, move |_| saw_retry.store(true, Ordering::Release));
        let outcome = held.release();
        let trace = button::finish_recording(x);
        if changed_client_pointer {
            assert_eq!(
                peer.all_master_pointer_buttons().unwrap(),
                before_retry,
                "the retry released a different master instead of leaving both holds alone"
            );
        }
        assert_eq!(
            trace.grabs.len(),
            1,
            "ledger reopened the release allowance"
        );
        assert_eq!(
            retried.load(Ordering::Acquire),
            !up_sent && verification_open && !changed_client_pointer,
            "only the seat's proved-down button gets another up"
        );
        assert_eq!(
            all_up(),
            (up_sent || verification_open) && !other_master,
            "independent master button state after ledger cleanup"
        );
        assert_eq!(
            outcome,
            if up_sent && !other_master {
                HeldStateDisposition::NoneHeld
            } else {
                HeldStateDisposition::Unknown
            }
        );
        if !up_sent && !verification_open {
            // The test owns this private server and intentionally left the hold in place.
            x.post_pointer_button(LEFT, false).unwrap();
        }
        if let Some((anchor, master)) = original {
            button::set_client_pointer(&peer, anchor, master);
            x.post_pointer_button(LEFT, false).unwrap();
        }
        if let Some((x, _)) = other {
            x.post_pointer_button(LEFT, false).unwrap();
            assert!(all_up());
        }
    }

    #[test]
    #[ignore = "ci: x11"]
    fn native_x11_expired_catcher_setup_still_sends_up_on_the_live_wire() {
        let display = std::env::var("CK_X11_POINTER_DISPLAY").unwrap();
        let authority = std::env::var_os("XAUTHORITY").unwrap();
        let server = x11::ProvenX11Server::for_fixture(&display, Some(authority.as_ref())).unwrap();
        let seat = Arc::new(Seat::open_proven(&server).unwrap());
        let x = &seat.connection;
        let peer = x.reopen_proven().unwrap();
        let owner = x11::fixture::keyboard::PeerWindow::open(&display, Some(x.root()));
        x.post_pointer_motion((45, 45)).unwrap();
        let before = seat.sample().unwrap();
        let mut capture = None;
        let mut debt = None;
        seat.post_pointer(
            Event::Button(LEFT, true),
            before.inputs,
            Some(x.prepare_pointer_press(LEFT)),
            &mut debt,
            &mut capture,
            || Ok(()),
        )
        .unwrap()
        .unwrap();
        assert_eq!(owner.button_events(), [(owner.window, LEFT, true)]);
        assert!(buttons_match(&seat, Some(LEFT)).unwrap());

        button::after_next_release_window_map(x, |_| {
            let setup_end = x11::current_deadline().unwrap();
            let resume = setup_end + Duration::from_millis(12);
            std::thread::sleep(resume.saturating_duration_since(Instant::now()));
            assert!(Instant::now() >= resume);
            assert!(Instant::now() < setup_end + Duration::from_millis(75));
        });
        let posted = seat.post_pointer(
            Event::Button(LEFT, false),
            before.inputs,
            None,
            &mut debt,
            &mut capture,
            || Ok(()),
        );
        let masters = peer.all_master_pointer_buttons().unwrap();
        assert!(
            masters
                .iter()
                .all(|(_, mask)| mask.iter().all(|&word| word == 0)),
            "setup expiry left a button held: post_error={:?}, buttons={masters:?}",
            posted.as_ref().err()
        );
        let observed = posted.unwrap().unwrap();
        assert!(observed.catcher.is_none());
        assert_eq!(owner.button_events(), [(owner.window, LEFT, false)]);
        x.check()
            .expect("expired catcher setup must not retire the seat wire");
    }

    #[test]
    #[ignore = "ci: x11"]
    fn native_x11_posting_cutoff_during_release_grab_still_sends_up() {
        let display = std::env::var("CK_X11_POINTER_DISPLAY").unwrap();
        let authority = std::env::var_os("XAUTHORITY").unwrap();
        let server = x11::ProvenX11Server::for_fixture(&display, Some(authority.as_ref())).unwrap();
        let seat = Arc::new(Seat::open_proven(&server).unwrap());
        let x = &seat.connection;
        let peer = x.reopen_proven().unwrap();
        let owner = x11::fixture::keyboard::PeerWindow::open(&display, Some(x.root()));
        x.post_pointer_motion((45, 45)).unwrap();
        let before = seat.sample().unwrap();
        let mut capture = None;
        let mut debt = None;
        seat.post_pointer(
            Event::Button(LEFT, true),
            before.inputs,
            Some(x.prepare_pointer_press(LEFT)),
            &mut debt,
            &mut capture,
            || Ok(()),
        )
        .unwrap()
        .unwrap();
        assert_eq!(owner.button_events(), [(owner.window, LEFT, true)]);
        assert!(buttons_match(&seat, Some(LEFT)).unwrap());

        let cutoff = Instant::now() + Duration::from_millis(30);
        button::after_next_server_grab(x, move || {
            std::thread::sleep(cutoff.saturating_duration_since(Instant::now()));
            assert!(Instant::now() >= cutoff);
        });
        button::before_next_button_release(x, |x| {
            assert!(x11::current_deadline().is_some_and(|end| Instant::now() < end));
            assert_eq!(
                x.post_pointer_button(LEFT, true),
                Err(x11::Error::Connection)
            );
            assert_eq!(
                x.post_pointer_button(LEFT, false),
                Err(x11::Error::Connection)
            );
            assert_eq!(x.post_pointer_motion((46, 46)), Err(x11::Error::Connection));
        });
        let posted = {
            let _posting = x11::bracket_scope(cutoff);
            let posted = seat.post_pointer(
                Event::Button(LEFT, false),
                before.inputs,
                None,
                &mut debt,
                &mut capture,
                || Ok(()),
            );
            assert_eq!(
                x.post_pointer_button(LEFT, true),
                Err(x11::Error::Connection)
            );
            posted
        };
        let masters = peer.all_master_pointer_buttons().unwrap();
        assert!(!masters.is_empty());
        assert!(
            masters
                .iter()
                .all(|(_, mask)| mask.iter().all(|&word| word == 0)),
            "owed up did not clear the server's hold: post_error={:?}, buttons={masters:?}",
            posted.as_ref().err()
        );
        assert!(
            posted.unwrap().is_err(),
            "late attribution must not be accepted"
        );
        x.check()
            .expect("the release grab must unwind on the retained wire");
    }

    #[test]
    #[ignore = "ci: requires the hosted GTK 4 fixture and private Xvfb/Openbox"]
    fn native_x11_gtk4_release_receipt() {
        // GTK 4.14's accessibility API reports a zero screen origin. Measure
        // delivery without changing the production check that rejects it.
        let display = std::env::var("DISPLAY").unwrap();
        let state = std::env::var("CK_GTK_POINTER_STATE").unwrap();
        let events = || std::fs::read_to_string(&state).unwrap();
        let wait_for_events = |expected: &str| {
            let until = Instant::now() + Duration::from_secs(2);
            loop {
                let received = events();
                if received == expected || Instant::now() >= until {
                    return received;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        assert_eq!(events(), "0 0\n");
        let server = x11::ProvenX11Server::for_fixture(&display, None).unwrap();
        let seat = Arc::new(Seat::open_proven(&server).unwrap());
        let x = &seat.connection;
        let id = x.active_window().unwrap().unwrap();
        let (left, top) = x.translate(id, x.root()).unwrap();
        let point = (left as i16 + 35, top as i16 + 35);
        let target = Arc::new(seat.record(id).unwrap());
        let recorder = x.button_recorder();
        for (gesture, end, expected_count) in [
            ("click", None, 1),
            ("drag", Some((point.0 + 30, point.1 + 20)), 2),
        ] {
            let before_events = events();
            let press = PointerPress::new(target.clone(), target.clone()).unwrap();
            x.post_pointer_motion(point).unwrap();
            assert_eq!(x.window_at(point).unwrap(), id);
            let before = seat.sample().unwrap();
            let capture = recorder
                .as_ref()
                .map_err(|error| format!("RECORD setup failed: {error:?}"))
                .and_then(|recorder| {
                    recorder
                        .start(x)
                        .map_err(|error| format!("RECORD start failed: {error:?}"))
                });
            let (mut capture, mut recorder_error) = match capture {
                Ok(capture) => (Some(capture), None),
                Err(error) => (None, Some(error)),
            };
            let mut debt = None;
            let posted_at = Instant::now();
            let down = seat
                .post_pointer(
                    Event::Button(LEFT, true),
                    before.inputs,
                    Some(x.prepare_pointer_press(LEFT)),
                    &mut debt,
                    &mut capture,
                    || Ok(()),
                )
                .unwrap()
                .unwrap();
            // Openbox freezes the pointer on its passive button grab until
            // it replays the press. For the click, the production wait for
            // that replay runs before the release, with no fixture barrier.
            // The drag keeps the barrier: its first motion would otherwise
            // meet the freeze, and that wait covers only the release.
            let pressed = format!("{expected_count} {}\n", expected_count - 1);
            if end.is_none() {
                let replayed = replay::Press {
                    time: down.button_time,
                    approved_client: press.approved_client,
                    posted_at,
                };
                replay::await_press_replay(
                    &seat,
                    &mut capture,
                    &replayed,
                    replay::wait_end(&replayed, None),
                    &mut || Ok(()),
                )
                .unwrap();
            } else {
                assert_eq!(
                    wait_for_events(&pressed),
                    pressed,
                    "GTK 4 {gesture} press delivery"
                );
            }
            if let Some(end) = end {
                assert!(buttons_match(&seat, Some(LEFT)).unwrap());
                seat.post_pointer(
                    Event::Motion(end),
                    before.inputs,
                    None,
                    &mut debt,
                    &mut capture,
                    || Ok(()),
                )
                .unwrap()
                .unwrap();
                assert_eq!(x.pointer_position().unwrap(), end);
            }
            button::start_recording(x);
            let up = seat
                .post_pointer(
                    Event::Button(LEFT, false),
                    before.inputs,
                    None,
                    &mut debt,
                    &mut capture,
                    || Ok(()),
                )
                .unwrap()
                .unwrap();
            let trace = button::finish_recording(x);
            let all_up = buttons_match(&seat, None).unwrap();
            let deliveries = capture.and_then(|capture| match capture.deliveries() {
                Ok(deliveries) => Some(deliveries),
                Err(error) => {
                    recorder_error = Some(format!("RECORD delivery read failed: {error:?}"));
                    None
                }
            });
            let deliveries = deliveries.as_deref();
            let completed = approved_press_recipient(
                press.approved_client,
                x.root(),
                LEFT,
                down.button_time,
                &up,
                deliveries,
            );
            let (outcome, reason) = if up.caught_release {
                ("dispatch_failed", "release observed at catcher")
            } else if !all_up {
                ("dispatch_outcome_unknown", "all buttons up not confirmed")
            } else if completed {
                (
                    "completed",
                    "approved-client press/release receipt verified",
                )
            } else {
                let reason = match (press.approved_client, up.catcher, deliveries) {
                    (_, _, None) => recorder_error.as_deref().unwrap_or("no RECORD capture"),
                    (None, _, _) => "approved client not verified by XRes",
                    (_, None, _) => "release catcher not verified",
                    (_, Some(catcher), Some([_, release])) if release.event == catcher => {
                        "release delivered to catcher"
                    }
                    (Some(client), _, Some([down, up]))
                        if down.recipient != client || up.recipient != client =>
                    {
                        "both core deliveries did not go to the approved client"
                    }
                    (_, _, Some([_, _])) => "core button pair did not match the gesture",
                    _ => "RECORD did not return exactly two core button deliveries",
                };
                ("dispatch_outcome_unknown", reason)
            };
            let expected_events = format!("{expected_count} {expected_count}\n");
            let received = wait_for_events(&expected_events);
            let core_routes = deliveries.map(|deliveries| {
                deliveries
                    .iter()
                    .map(|event| {
                        (
                            if event.down { "press" } else { "release" },
                            event.recipient,
                            event.event,
                        )
                    })
                    .collect::<Vec<_>>()
            });
            println!(
                "gtk4 {gesture}: posting-layer diagnosis only (not the wire outcome): \
                 outcome={outcome} reason={reason:?} all_buttons_up={all_up} grab_hold={:?} \
                 routing: gtk4_window={id:#x} gtk4_press_release_totals={:?}->{:?} \
                 approved_client={:?} core_routes(direction,client,window)={core_routes:?} \
                 catcher_releases={:?}",
                trace.grabs,
                before_events.trim(),
                received.trim(),
                press.approved_client,
                trace.releases,
            );
            assert!(all_up, "GTK 4 {gesture} left a button held");
            assert_eq!(received, expected_events, "GTK 4 {gesture} deliveries");
        }
    }

    #[test]
    #[ignore = "ci: requires the GTK 4 fixture and private Xvfb/Openbox holding its replay past the wait bound"]
    fn native_x11_gtk4_release_past_the_wait_bound() {
        // Openbox is made to hold its first replay longer than the release
        // wait and the late drain together. The release then goes out at
        // the bound, once, and is reported as unknown, as before the wait.
        let display = std::env::var("DISPLAY").unwrap();
        let state = std::env::var("CK_GTK_POINTER_STATE").unwrap();
        let events = || std::fs::read_to_string(&state).unwrap();
        assert_eq!(events(), "0 0\n");
        let server = x11::ProvenX11Server::for_fixture(&display, None).unwrap();
        let seat = Arc::new(Seat::open_proven(&server).unwrap());
        let x = &seat.connection;
        let id = x.active_window().unwrap().unwrap();
        let (left, top) = x.translate(id, x.root()).unwrap();
        let point = (left as i16 + 35, top as i16 + 35);
        let target = Arc::new(seat.record(id).unwrap());
        let recorder = x.button_recorder().unwrap();
        let press = PointerPress::new(target.clone(), target).unwrap();
        let approved_client = press.approved_client;
        x.post_pointer_motion(point).unwrap();
        let before = seat.sample().unwrap();
        let mut held = Held {
            seat: &seat,
            press: Some((LEFT, press)),
            debt: None,
            capture: Some(recorder.start(x).unwrap()),
            deadline: None,
        };
        let posted_at = Instant::now();
        let down = seat
            .post_pointer(
                Event::Button(LEFT, true),
                before.inputs,
                Some(x.prepare_pointer_press(LEFT)),
                &mut held.debt,
                &mut held.capture,
                || Ok(()),
            )
            .unwrap()
            .unwrap();
        let replayed = replay::Press {
            time: down.button_time,
            approved_client,
            posted_at,
        };
        let end = replay::wait_end(&replayed, None);
        replay::await_press_replay(&seat, &mut held.capture, &replayed, end, &mut || Ok(()))
            .unwrap();
        let waited = posted_at.elapsed();
        assert!(waited >= replay::PRESS_BOUND, "{waited:?}");
        button::start_recording(x);
        let released = seat
            .post_pointer(
                Event::Button(LEFT, false),
                before.inputs,
                None,
                &mut held.debt,
                &mut held.capture,
                || Ok(()),
            )
            .unwrap();
        let second = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let sent = second.clone();
        button::before_next_button_release(x, move |_| {
            sent.store(true, std::sync::atomic::Ordering::Release)
        });
        let disposition = held.release();
        let trace = button::finish_recording(x);
        println!(
            "gtk4 click past the wait bound: waited={waited:?} release={:?} held_state={disposition:?} \
             release_transactions={} seat_live={}",
            released.as_ref().err(),
            trace.grabs.len(),
            seat.is_live(),
        );
        assert_eq!(released.err(), Some(input::UNAVAILABLE));
        assert_eq!(trace.grabs.len(), 1, "a second release transaction ran");
        assert!(
            !second.load(std::sync::atomic::Ordering::Acquire),
            "a second up was sent"
        );
        // Once Openbox replays, GTK gets the press and then the one release.
        let until = Instant::now() + Duration::from_secs(2);
        while events() != "1 1\n" && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(events(), "1 1\n");
        let peer = x.reopen_proven().unwrap();
        assert!(peer
            .all_master_pointer_buttons()
            .unwrap()
            .iter()
            .all(|(_, mask)| mask.iter().all(|&word| word == 0)));
    }

    const ROOT: u32 = 1;
    const CLIENT: u32 = 10;
    const TARGET: u32 = 100;
    const CLIENT_RECT: Rect = Rect {
        x: 348,
        y: 311,
        width: 328,
        height: 160,
    };

    fn frame() -> FrameEvidence {
        let rect = Rect {
            x: 347,
            y: 291,
            width: 330,
            height: 185,
        };
        FrameEvidence {
            frame: OuterFrame {
                id: 20,
                owner: 200,
                rect,
            },
            parent: ROOT,
            direct_client: true,
            facts: WindowFacts {
                input_output: true,
                override_redirect: false,
                viewable: true,
                visual: 33,
                depth: 24,
                border: 0,
                rect,
            },
            managed_clients: vec![CLIENT],
        }
    }

    #[test]
    fn decorated_top_level_can_match_an_exclusive_foreign_outer_frame() {
        assert_eq!(
            frame().bind(CLIENT, ROOT, TARGET, CLIENT_RECT),
            Some(frame().frame)
        );
    }

    #[cfg(feature = "desk-probe")]
    #[test]
    fn desk_probe_maps_showing_file_chooser_to_exact_outer_frame() {
        let frame = frame().frame;
        let geometry = DeskProbeWindowExtents {
            client: CLIENT_RECT,
            frame: Some(frame),
        };
        let role = (19, "file chooser".to_owned());
        let showing = [1 << SHOWING];
        let outer = screen_extents(frame.rect);
        assert_eq!(
            geometry.match_child(&role, Some(&showing), Some(outer)),
            Ok(Some("decoration_frame"))
        );
        assert_eq!(
            geometry.match_child(&role, Some(&showing), Some(screen_extents(CLIENT_RECT))),
            Ok(Some("client"))
        );
        assert_eq!(
            geometry.match_child(&role, Some(&[0]), Some(outer)),
            Ok(None)
        );
        assert_eq!(
            geometry.match_child(
                &role,
                Some(&showing),
                Some((outer.0 + 1, outer.1, outer.2, outer.3))
            ),
            Ok(None)
        );
        assert_eq!(
            geometry.match_child(&role, Some(&showing), None),
            Err(x11::Error::Unreadable)
        );
    }

    #[test]
    fn outer_frame_cannot_bind_two_clients() {
        let mut evidence = frame();
        evidence.managed_clients.push(11);
        assert_eq!(evidence.bind(CLIENT, ROOT, TARGET, CLIENT_RECT), None);
    }

    #[test]
    fn override_redirect_envelope_cannot_bind_outer_frame() {
        let mut evidence = frame();
        evidence.facts.override_redirect = true;
        assert_eq!(evidence.bind(CLIENT, ROOT, TARGET, CLIENT_RECT), None);
    }

    #[test]
    fn frame_must_enclose_the_client() {
        let mut evidence = frame();
        evidence.frame.rect.width = CLIENT_RECT.width;
        assert_eq!(evidence.bind(CLIENT, ROOT, TARGET, CLIENT_RECT), None);
    }

    #[test]
    fn outer_frame_must_be_owned_by_another_process() {
        let mut evidence = frame();
        evidence.frame.owner = TARGET;
        assert_eq!(evidence.bind(CLIENT, ROOT, TARGET, CLIENT_RECT), None);
    }
}
