//! Which field gets the input of an app that was behind.
//!
//! Windows clears the focus of a window that goes to the back, so before the
//! front nobody can say where the input would go. Once the app is in front its
//! focus is read, with every check that typing needs, and the input goes out
//! only when it is a field the conversation has been told about.

use crate::app_state::source::ElementHandle;
use std::time::{Duration, Instant};

/// How long an app that has just come forward may take to say which control
/// has the focus. It is a quarter of the time the app may stay in front.
pub(super) const FOCUS_WAIT: Duration = Duration::from_millis(125);
/// An app can first focus its window and then, a moment later, the control in
/// it. The focus counts once this many looks in a row found the same one.
const STEADY_LOOKS: usize = 3;

/// Why nothing is sent.
#[derive(Debug)]
pub(super) enum Refusal {
    /// A check failed, for the reason with this name.
    Failed(&'static str),
    /// Somebody stopped the call. Running out of time is a failed check, so
    /// that the agent isn't told that it was interrupted.
    Cancelled,
    /// Every check passed, but the conversation doesn't know this field.
    NotKnown(ElementHandle),
}

/// The app in front, as this decision sees it.
pub(super) trait FrontedApp {
    /// What [`Self::read`] returns beside the element.
    type Reading;

    fn now(&self) -> Instant;
    fn pause(&self);
    /// The app is still in front, nobody uses the machine, and the call still
    /// runs.
    fn undisturbed(&self) -> Result<(), Refusal>;
    /// The window that Windows says has the focus in the app's thread.
    fn focus_window(&self) -> Option<u32>;
    /// Read the focused element once. A password field, and one that can't be
    /// read, is an error.
    fn read(&self) -> Result<(ElementHandle, Self::Reading), &'static str>;
}

/// Wait until an app that has just come forward says steadily which window has
/// the focus. Windows clears it whenever the app goes back, so every piece that
/// brings the app forward again needs this, not only the first.
pub(super) fn wait_for_focus<A: FrontedApp>(app: &A, end: Instant) -> Result<(), Refusal> {
    let wait_end = end.min(app.now() + FOCUS_WAIT);
    let mut last = None;
    let mut looks = 0;
    loop {
        app.undisturbed()?;
        let focus = app.focus_window();
        looks = if focus.is_some() && focus == last {
            looks + 1
        } else {
            usize::from(focus.is_some())
        };
        last = focus;
        if looks == STEADY_LOOKS {
            return Ok(());
        }
        if app.now() >= wait_end {
            return Err(Refusal::Failed("focus_unreadable"));
        }
        app.pause();
    }
}

/// Wait for the focus and read the field that has it. `known` holds the fields
/// the conversation has been told about; None means that this key can't enter
/// or change text, so any field may get it.
pub(super) fn known_field<A: FrontedApp>(
    app: &A,
    known: Option<&[ElementHandle]>,
    end: Instant,
) -> Result<(ElementHandle, A::Reading), Refusal> {
    wait_for_focus(app, end)?;
    let (element, reading) = app.read().map_err(Refusal::Failed)?;
    app.undisturbed()?;
    if app.now() >= end {
        return Err(Refusal::Failed("focus_unreadable"));
    }
    match known {
        Some(known)
            if !known
                .iter()
                .any(|field| field.same_element(element.as_ref())) =>
        {
            Err(Refusal::NotKnown(element))
        }
        _ => Ok((element, reading)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app_state::source::RawElement;
    use std::cell::{Cell, RefCell};

    fn field(number: u64) -> ElementHandle {
        RawElement::fixture(number, "AXTextField").handle
    }

    /// An app whose focus follows a script, one entry per millisecond.
    struct App {
        start: Instant,
        at: Cell<u64>,
        focus: Vec<Option<u32>>,
        disturbed_at: Option<(u64, fn() -> Refusal)>,
        read_takes: u64,
        read: Result<u64, &'static str>,
        steps: RefCell<Vec<&'static str>>,
    }

    impl App {
        fn new(focus: Vec<Option<u32>>, read: Result<u64, &'static str>) -> Self {
            Self {
                start: Instant::now(),
                at: Cell::new(0),
                focus,
                disturbed_at: None,
                read_takes: 0,
                read,
                steps: RefCell::default(),
            }
        }

        fn decide(&self, known: Option<&[ElementHandle]>) -> Result<ElementHandle, Refusal> {
            known_field(self, known, self.start + Duration::from_millis(400))
                .map(|(element, ())| element)
        }

        fn reads(&self) -> usize {
            self.steps
                .borrow()
                .iter()
                .filter(|step| **step == "read")
                .count()
        }
    }

    impl FrontedApp for App {
        type Reading = ();

        fn now(&self) -> Instant {
            self.start + Duration::from_millis(self.at.get())
        }
        fn pause(&self) {
            self.at.set(self.at.get() + 1);
        }
        fn undisturbed(&self) -> Result<(), Refusal> {
            match self.disturbed_at {
                Some((at, why)) if self.at.get() >= at => Err(why()),
                _ => Ok(()),
            }
        }
        fn focus_window(&self) -> Option<u32> {
            let last = self.focus.len() - 1;
            self.focus[last.min(self.at.get() as usize)]
        }
        fn read(&self) -> Result<(ElementHandle, ()), &'static str> {
            self.steps.borrow_mut().push("read");
            self.at.set(self.at.get() + self.read_takes);
            self.read.map(|number| (field(number), ()))
        }
    }

    #[test]
    fn windows_front_focus_accepts_only_a_field_the_conversation_knows() {
        let app = App::new(vec![Some(9)], Ok(1));
        assert!(app
            .decide(Some(&[field(2), field(1)]))
            .unwrap()
            .same_element(field(1).as_ref()));
        for known in [vec![], vec![field(2)]] {
            let app = App::new(vec![Some(9)], Ok(1));
            let Err(Refusal::NotKnown(found)) = app.decide(Some(&known)) else {
                panic!("an unknown field must be named, not used");
            };
            assert!(found.same_element(field(1).as_ref()));
        }
        // A navigation key enters nothing, wherever it goes.
        assert!(App::new(vec![Some(9)], Ok(1)).decide(None).is_ok());
    }

    #[test]
    fn windows_front_focus_refuses_a_password_field_even_when_it_is_known() {
        let app = App::new(vec![Some(9)], Err("secure_field_focused"));
        assert!(matches!(
            app.decide(Some(&[field(1)])),
            Err(Refusal::Failed("secure_field_focused"))
        ));
    }

    #[test]
    fn windows_front_focus_waits_for_a_late_focus_and_reads_it_once() {
        let mut late = vec![None; 40];
        late.push(Some(9));
        let app = App::new(late, Ok(1));
        assert!(app.decide(Some(&[field(1)])).is_ok());
        assert_eq!(app.reads(), 1);
        assert!(app.at.get() >= 40);

        // A busy machine lets the app run only a while after it came forward.
        let mut late = vec![None; 100];
        late.push(Some(9));
        assert!(App::new(late, Ok(1)).decide(Some(&[field(1)])).is_ok());

        // The window has the focus first, then its field.
        let app = App::new(vec![Some(5), Some(5), Some(9)], Ok(1));
        assert!(app.decide(Some(&[field(1)])).is_ok());
        assert_eq!(app.reads(), 1);
        assert_eq!(app.at.get(), 4);
    }

    #[test]
    fn windows_front_focus_is_waited_for_again_without_another_choice_of_field() {
        let app = App::new(vec![None, None, Some(5), Some(9)], Ok(1));
        let end = app.start + Duration::from_millis(400);
        assert!(wait_for_focus(&app, end).is_ok());
        assert_eq!((app.at.get(), app.reads()), (5, 0));

        let mut app = App::new(vec![None], Ok(1));
        app.disturbed_at = Some((3, || Refusal::Failed("person_active")));
        assert!(matches!(
            wait_for_focus(&app, end),
            Err(Refusal::Failed("person_active"))
        ));
    }

    #[test]
    fn windows_front_focus_that_never_comes_refuses_within_the_bound() {
        for focus in [vec![None], (0..200).map(Some).collect()] {
            let app = App::new(focus, Ok(1));
            assert!(matches!(
                app.decide(Some(&[field(1)])),
                Err(Refusal::Failed("focus_unreadable"))
            ));
            assert_eq!(app.reads(), 0);
            assert_eq!(app.at.get(), FOCUS_WAIT.as_millis() as u64);
        }
    }

    #[test]
    fn windows_front_focus_stops_waiting_when_the_person_comes_back() {
        let mut app = App::new(vec![None], Ok(1));
        app.disturbed_at = Some((3, || Refusal::Failed("person_active")));
        assert!(matches!(
            app.decide(Some(&[field(1)])),
            Err(Refusal::Failed("person_active"))
        ));
        assert_eq!((app.at.get(), app.reads()), (3, 0));
    }

    #[test]
    fn windows_front_focus_looks_for_the_person_again_after_the_read() {
        // Reading the field can take a while, and the person may act meanwhile.
        let mut app = App::new(vec![Some(9)], Ok(1));
        app.read_takes = 20;
        app.disturbed_at = Some((10, || Refusal::Failed("person_active")));
        assert!(matches!(
            app.decide(Some(&[field(1)])),
            Err(Refusal::Failed("person_active"))
        ));
        assert_eq!(app.reads(), 1);
    }

    #[test]
    fn windows_front_focus_tells_running_out_of_time_from_a_cancel() {
        // The read ends when the app has to go back.
        let mut app = App::new(vec![Some(9)], Ok(1));
        app.read_takes = 400;
        assert!(matches!(
            app.decide(Some(&[field(1)])),
            Err(Refusal::Failed("focus_unreadable"))
        ));
        assert_eq!(app.reads(), 1);

        app = App::new(vec![Some(9)], Ok(1));
        app.disturbed_at = Some((1, || Refusal::Cancelled));
        assert!(matches!(
            app.decide(Some(&[field(1)])),
            Err(Refusal::Cancelled)
        ));
        assert_eq!(app.reads(), 0);
    }
}
