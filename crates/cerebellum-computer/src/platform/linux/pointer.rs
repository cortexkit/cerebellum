//! X11 takeover posts are seat-wide. Window and accessibility checks authorize
//! each destination, not just the application or the first point in a gesture.

use std::time::{Duration, Instant};

use cerebellum_linux::x11::{Connection, Rect};

use super::input::{self, bracket, Seat, PERSON};
use super::{atspi, tree, Error, Source};
use crate::dispatch::{BracketReport, CutoffGate};
use crate::platform::process_event::SequencePostFailure;
use crate::platform::{
    GlobalPointerGuard, GlobalScrollGuard, HeldStateDisposition, ProcessGrant, SyntheticAction,
    SyntheticPoint, SyntheticScrollAxis, SyntheticScrollUnit,
};

pub const UNVERIFIABLE: &str = "pointer_target_unverifiable";
pub const NOT_FRONTMOST: &str = "target_focus_mismatch";
const LEFT: u8 = 1;
const SHOWING: usize = 25;
type Point = (i16, i16);

impl Source {
    fn pointer_floor(
        &self,
        grant: &ProcessGrant,
        rect: Rect,
        point: Point,
        deadline: Instant,
    ) -> Result<(), &'static str> {
        let open = self.open(grant, deadline).map_err(|_| UNVERIFIABLE)?;
        let point = (i32::from(point.0), i32::from(point.1));
        let extents = (rect.x, rect.y, rect.width as i32, rect.height as i32);
        atspi::bounded(deadline, async {
            let bus = &open.live.bus;
            let mut top = None;
            for child in bus.children(&open.root).await? {
                let child = child.ok_or(Error::Unreadable)?;
                if child.peer != open.root.peer {
                    return Err(Error::Unreadable);
                }
                if tree::role(&bus.role(&child).await?) == "AXWindow"
                    && tree::state(&bus.state(&child).await?, SHOWING).ok_or(Error::Unreadable)?
                    && bus.screen_extents(&child).await? == extents
                    && top.replace(child).is_some()
                {
                    return Err(Error::Unreadable);
                }
            }
            let mut current = top.ok_or(Error::Unreadable)?;
            let mut seen = std::collections::HashSet::new();
            for _ in 0..64 {
                if current.peer != open.root.peer || !seen.insert(current.clone()) {
                    return Err(Error::Unreadable);
                }
                if tree::password(&bus.role(&current).await?)
                    || tree::payment(&bus.attributes(&current).await?)
                {
                    return Err(Error::Unreadable);
                }
                match bus.accessible_at_screen_point(&current, point).await? {
                    Some(child) if child != current => {
                        if child.peer != open.root.peer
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
                            if child.peer != open.root.peer {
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
        self.same_epoch(open.live.epoch).map_err(|_| UNVERIFIABLE)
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
) -> Result<Rect, &'static str> {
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
    Ok(rect)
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
        let mut held = Held { seat, button: None };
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
            stop()?;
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
                let rect = contained(x, id, target.grant, point)?;
                self.source
                    .pointer_floor(target.grant, rect, point, deadline)?;
                if !target.window.current()
                    || !target.active().unwrap_or(false)
                    || contained(x, id, target.grant, point)? != rect
                    || !buttons_match(seat, holding)?
                    || matches!(event, Event::Button(..))
                        && x.pointer_position().ok() != Some(point)
                {
                    return Err(UNVERIFIABLE);
                }
                stop()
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
                check(point, event, held.button, report.posts_returned != 0)?;
                if matches!(event, Event::Motion(_)) && x.pointer_position().ok() == Some(point) {
                    continue;
                }
                let down = matches!(event, Event::Button(_, true));
                let observed = seat.post_pointer(event, baseline.inputs, || {
                    stop()?;
                    if cutoff.is_some_and(|gate| !gate.begin_post(down)) {
                        return Err("fronting_bound_exceeded");
                    }
                    if let Event::Button(button, true) = event {
                        held.button = Some(button);
                    }
                    Ok(())
                })?;
                last_post = Some(Instant::now());
                report.posts_returned += 1;
                report.generation_verifications += 1;
                if matches!(event, Event::Button(_, false)) {
                    if !buttons_match(seat, None)? {
                        return Err(UNVERIFIABLE);
                    }
                    held.button = None;
                }
                if held.button.is_none() {
                    if let Some(gate) = cutoff {
                        gate.all_released();
                    }
                }
                observed?;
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
            // A failed guard after a press retains its reason even when the
            // paired cleanup post has to be sent without a recipient check.
            bracket::failure(reason, report.posts_returned, disposition)
        })
    }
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
    button: Option<u8>,
}

impl Held<'_> {
    fn release(&mut self) -> HeldStateDisposition {
        let Some(button) = self.button.take() else {
            return HeldStateDisposition::NoneHeld;
        };
        if self.seat.release_button(button).is_ok()
            && self
                .seat
                .connection
                .all_master_pointer_buttons()
                .is_ok_and(|masters| {
                    masters
                        .iter()
                        .all(|(_, mask)| mask.iter().all(|&word| word == 0))
                })
        {
            HeldStateDisposition::Released { posts_returned: 1 }
        } else {
            HeldStateDisposition::Unknown
        }
    }
}

impl Drop for Held<'_> {
    fn drop(&mut self) {
        self.release();
    }
}
