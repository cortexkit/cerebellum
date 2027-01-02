use super::*;

const PERSON: Process = Process(10, 100);
const APP: Process = Process(20, 200);
const HELPER: Process = Process(21, 210);
const OTHER: Process = Process(30, 300);

#[derive(Clone, Copy)]
enum Change {
    Front(Process),
    UnreadableFront,
    Click,
    CommandTab,
    Return,
    PlainKey,
    Scroll,
    Gap,
}

struct Screen {
    now: u64,
    front: Option<Process>,
    locked: bool,
    input: Option<HardwareInputSnapshot>,
    latest_front_switch: Option<u64>,
    changes: std::collections::VecDeque<(u64, Change)>,
    first_works: bool,
    before_first: Option<Change>,
    before_fallback: Option<Change>,
    requests: Vec<(bool, u32)>,
    restored: Option<std::sync::mpsc::Sender<()>>,
}

impl Screen {
    fn apply(&mut self, change: Change) {
        match change {
            Change::Front(front) => self.front = Some(front),
            Change::UnreadableFront => self.front = None,
            Change::Click | Change::CommandTab | Change::Return => {
                self.input.as_mut().unwrap().last_input_ms = Some(self.now);
                self.latest_front_switch = Some(self.now);
            }
            Change::PlainKey | Change::Scroll => {
                self.input.as_mut().unwrap().last_input_ms = Some(self.now);
            }
            Change::Gap => self.input = None,
        }
    }

    fn advance(&mut self, by: u64) {
        self.now += by;
        while let Some((_, change)) = self.changes.front().filter(|(at, _)| *at <= self.now) {
            let change = *change;
            self.changes.pop_front();
            self.apply(change);
        }
    }
}

#[derive(Clone)]
struct FakeDesk(Arc<Mutex<Screen>>);

impl Default for FakeDesk {
    fn default() -> Self {
        Self(Arc::new(Mutex::new(Screen {
            now: 100,
            front: Some(PERSON),
            locked: false,
            input: Some(HardwareInputSnapshot {
                coverage_start_ms: 0,
                last_input_ms: None,
            }),
            latest_front_switch: None,
            changes: Default::default(),
            first_works: true,
            before_first: None,
            before_fallback: None,
            requests: Vec::new(),
            restored: None,
        })))
    }
}

impl Desk for FakeDesk {
    fn now(&self) -> u64 {
        self.0.lock().unwrap().now
    }
    fn pause(&self) {
        self.0.lock().unwrap().advance(LATE_FRONT_POLL_MS);
    }
    fn front(&self) -> Option<Process> {
        self.0.lock().unwrap().front
    }
    fn locked(&self) -> bool {
        self.0.lock().unwrap().locked
    }
    fn front_switch_input(&self) -> Option<HardwareInputSnapshot> {
        let screen = self.0.lock().unwrap();
        Some(HardwareInputSnapshot {
            coverage_start_ms: screen.input?.coverage_start_ms,
            last_input_ms: screen.latest_front_switch,
        })
    }
    fn belongs_to(&self, front: Process, target: &Target) -> bool {
        front == target.process || (front == HELPER && target.process == APP)
    }
    fn bind_restore(&self, previous: Process) -> Option<Box<dyn RestoreHost>> {
        Some(Box::new(FakeRestore {
            desk: self.clone(),
            previous,
        }))
    }
}

struct FakeRestore {
    desk: FakeDesk,
    previous: Process,
}

impl FakeRestore {
    fn write(
        &self,
        pid: u32,
        fallback: bool,
        permit: &mut dyn cerebellum_computer::platform::RestoreWriteCheck,
    ) -> bool {
        {
            let mut screen = self.desk.0.lock().unwrap();
            let change = if fallback {
                screen.before_fallback.take()
            } else {
                screen.before_first.take()
            };
            if let Some(change) = change {
                screen.advance(1);
                screen.apply(change);
            }
        }
        if !permit.permit() {
            return false;
        }
        let mut screen = self.desk.0.lock().unwrap();
        assert_eq!(
            pid, self.previous.0,
            "the restore must request its bound process"
        );
        screen.requests.push((fallback, pid));
        if fallback || screen.first_works {
            screen.front = Some(self.previous);
            if let Some(restored) = screen.restored.take() {
                restored.send(()).unwrap();
            }
        }
        true
    }
}

impl RestoreHost for FakeRestore {
    fn now_ms(&mut self) -> u64 {
        self.desk.now()
    }
    fn pause_ms(&mut self, ms: u64) {
        self.desk.0.lock().unwrap().advance(ms);
    }
    fn frontmost_pid(&mut self) -> Option<u32> {
        self.desk.front().map(|process| process.0)
    }
    fn hardware_input_snapshot(&mut self) -> Option<HardwareInputSnapshot> {
        self.desk.0.lock().unwrap().input
    }
    fn request_front(&mut self, _: u32) -> bool {
        panic!("a restore must guard its native write")
    }
    fn request_front_while(
        &mut self,
        pid: u32,
        permit: &mut dyn cerebellum_computer::platform::RestoreWriteCheck,
    ) -> bool {
        self.write(pid, false, permit)
    }
    fn request_front_fallback_while(
        &mut self,
        pid: u32,
        permit: &mut dyn cerebellum_computer::platform::RestoreWriteCheck,
    ) -> bool {
        self.write(pid, true, permit)
    }
}

struct Action {
    lock: FrontingLock,
    desk: FakeDesk,
}

impl Action {
    fn new() -> Self {
        Self {
            lock: FrontingLock::isolated(),
            desk: FakeDesk::default(),
        }
    }

    fn register(&self, target: Process) -> Option<(Arc<State>, RegisteredWatch)> {
        register(
            &self.desk,
            &self.lock,
            Target {
                process: target,
                bundle: target.0.to_string(),
                executable_root: None,
            },
            self.lock.domain(),
            (1, 0, u64::from(target.0)),
            Arc::default(),
        )
    }

    fn run(&self, state: &Arc<State>, registered: &RegisteredWatch) -> Effect {
        watch(&self.desk, &self.lock, state, &|| {
            registered.stop.load(Ordering::Acquire) != 0
        });
        Observation(Arc::clone(state)).effect()
    }

    fn changed(&self, change: Change) {
        self.desk.0.lock().unwrap().apply(change);
    }

    fn requests(&self) -> Vec<(bool, u32)> {
        self.desk.0.lock().unwrap().requests.clone()
    }
}

#[test]
fn does_not_arm_for_an_already_front_target_a_helper_no_front_or_a_lock() {
    let action = Action::new();
    for front in [Some(APP), Some(HELPER), None] {
        action.desk.0.lock().unwrap().front = front;
        assert!(action.register(APP).is_none());
    }
    let mut screen = action.desk.0.lock().unwrap();
    screen.front = Some(PERSON);
    screen.locked = true;
    drop(screen);
    assert!(action.register(APP).is_none());
}

#[test]
fn does_not_poll_before_the_first_send() {
    let action = Action::new();
    let (state, registered) = action.register(APP).unwrap();
    action.changed(Change::Front(APP));
    assert_eq!(action.run(&state, &registered), Effect::None);
    assert_eq!(
        action.desk.now(),
        100,
        "the clock must not advance before sending"
    );
    assert!(action.requests().is_empty());
}

#[test]
fn press_watch_restores_while_the_addressed_call_is_still_blocked() {
    let action = Action::new();
    let (state, registered) = action.register(APP).unwrap();
    let completed = Arc::clone(&registered.done);
    let (restored, confirmation) = std::sync::mpsc::channel();
    action.desk.0.lock().unwrap().restored = Some(restored);
    let arm = Armed::launch(
        action.desk.clone(),
        action.lock.clone(),
        Arc::clone(&state),
        registered,
        || false,
    );

    // The stand-in provider raises its modal question and cannot return
    // until the concurrent watcher writes the previous app back.
    action
        .desk
        .0
        .lock()
        .unwrap()
        .changes
        .push_back((110, Change::Front(APP)));
    state.send_at(action.desk.now());
    confirmation
        .recv_timeout(crate::test_support::HANG_GUARD)
        .expect("the press is still blocked: its concurrent watch never restored");
    let (done, changed) = &*completed;
    let (finished, _) = changed
        .wait_timeout_while(
            done.lock().unwrap(),
            crate::test_support::HANG_GUARD,
            |done| !*done,
        )
        .unwrap();
    assert!(*finished);
    assert_eq!(arm.observation().effect(), Effect::Restored);
    assert_eq!(action.requests(), [(false, PERSON.0)]);
}

#[test]
fn a_late_helper_landing_uses_three_seconds_from_the_last_send() {
    let action = Action::new();
    let (state, registered) = action.register(APP).unwrap();
    state.send_at(100);
    action.desk.0.lock().unwrap().advance(900);
    state.send_at(1_000);
    action
        .desk
        .0
        .lock()
        .unwrap()
        .changes
        .push_back((3_990, Change::Front(HELPER)));
    assert_eq!(
        Observation(Arc::clone(&state)).effect(),
        Effect::None,
        "the reply is ready before the late front"
    );
    assert_eq!(action.run(&state, &registered), Effect::Restored);
    assert_eq!(action.requests(), [(false, PERSON.0)]);
}

#[test]
fn a_front_at_the_end_of_the_last_send_window_stays() {
    let action = Action::new();
    let (state, registered) = action.register(APP).unwrap();
    state.send_at(100);
    action
        .desk
        .0
        .lock()
        .unwrap()
        .changes
        .push_back((3_100, Change::Front(APP)));
    assert_eq!(action.run(&state, &registered), Effect::None);
    assert_eq!(action.desk.front(), Some(APP));
    assert!(action.requests().is_empty());
}

#[test]
fn observed_input_and_unknown_coverage_leave_the_target_in_front() {
    for change in [Change::Click, Change::Gap] {
        let action = Action::new();
        let (state, registered) = action.register(APP).unwrap();
        state.send_at(100);
        action.changed(Change::Front(APP));
        action.changed(change);
        assert_eq!(action.run(&state, &registered), Effect::Landed);
        assert!(action.requests().is_empty());
    }
}

#[test]
fn a_click_after_capture_but_before_the_send_wins() {
    let action = Action::new();
    let (state, registered) = action.register(APP).unwrap();
    action.desk.0.lock().unwrap().advance(10);
    action.changed(Change::Click);
    action.changed(Change::Front(APP));
    action.desk.0.lock().unwrap().advance(10);
    state.send_at(120);
    assert_eq!(action.run(&state, &registered), Effect::Landed);
    assert_eq!(action.desk.front(), Some(APP));
    assert!(action.requests().is_empty());
}

#[test]
fn plain_typing_and_scrolling_before_during_and_after_landing_do_not_prevent_restore() {
    let action = Action::new();
    let (state, registered) = action.register(APP).unwrap();
    state.send_at(100);
    action.changed(Change::PlainKey);
    let mut screen = action.desk.0.lock().unwrap();
    screen.changes.extend([
        (110, Change::Scroll),
        (200, Change::Front(APP)),
        (200, Change::PlainKey),
    ]);
    screen.first_works = false;
    screen.before_first = Some(Change::PlainKey);
    screen.before_fallback = Some(Change::Scroll);
    drop(screen);
    assert_eq!(action.run(&state, &registered), Effect::Restored);
    assert_eq!(action.requests(), [(false, PERSON.0), (true, PERSON.0)]);
}

#[test]
fn command_tab_return_and_a_click_just_before_landing_leave_the_target() {
    for change in [Change::CommandTab, Change::Return, Change::Click] {
        let action = Action::new();
        let (state, registered) = action.register(APP).unwrap();
        state.send_at(100);
        action
            .desk
            .0
            .lock()
            .unwrap()
            .changes
            .extend([(190, change), (200, Change::Front(APP))]);
        assert_eq!(action.run(&state, &registered), Effect::Landed);
        assert_eq!(action.desk.front(), Some(APP));
        assert!(action.requests().is_empty());
    }
}

#[test]
fn the_landing_lookback_excludes_a_click_two_and_a_half_seconds_old() {
    for (age, expected) in [(2_000, Effect::Landed), (2_500, Effect::Restored)] {
        let action = Action::new();
        let (state, registered) = action.register(APP).unwrap();
        state.send_at(100);
        action.changed(Change::Click);
        action
            .desk
            .0
            .lock()
            .unwrap()
            .changes
            .push_back((100 + age, Change::Front(APP)));
        assert_eq!(action.run(&state, &registered), expected);
        assert_eq!(action.requests().is_empty(), expected == Effect::Landed);
    }
}

#[test]
fn coverage_must_reach_the_later_of_the_capture_and_two_seconds_before_landing() {
    for (coverage_start_ms, expected) in [(600, Effect::Restored), (601, Effect::Landed)] {
        let action = Action::new();
        let (state, registered) = action.register(APP).unwrap();
        state.send_at(100);
        let mut screen = action.desk.0.lock().unwrap();
        screen.input.as_mut().unwrap().coverage_start_ms = coverage_start_ms;
        screen.changes.push_back((2_600, Change::Front(APP)));
        drop(screen);
        assert_eq!(action.run(&state, &registered), expected);
    }
}

#[test]
fn a_temporarily_unreadable_front_does_not_end_the_watch() {
    let action = Action::new();
    let (state, registered) = action.register(APP).unwrap();
    state.send_at(100);
    action
        .desk
        .0
        .lock()
        .unwrap()
        .changes
        .extend([(110, Change::UnreadableFront), (160, Change::Front(APP))]);
    assert_eq!(action.run(&state, &registered), Effect::Restored);
    assert_eq!(action.requests(), [(false, PERSON.0)]);
}

#[test]
fn final_writes_recheck_person_input_and_front_changes() {
    for change in [Change::Click, Change::Gap, Change::Front(OTHER)] {
        let action = Action::new();
        let (state, registered) = action.register(APP).unwrap();
        state.send_at(100);
        action.changed(Change::Front(APP));
        action.desk.0.lock().unwrap().before_first = Some(change);
        assert_eq!(action.run(&state, &registered), Effect::Landed);
        assert!(action.requests().is_empty());
    }

    let action = Action::new();
    let (state, registered) = action.register(APP).unwrap();
    state.send_at(100);
    action.changed(Change::Front(APP));
    let mut screen = action.desk.0.lock().unwrap();
    screen.first_works = false;
    screen.before_fallback = Some(Change::Click);
    drop(screen);
    assert_eq!(action.run(&state, &registered), Effect::Landed);
    assert_eq!(action.requests(), [(false, PERSON.0)]);
}

#[test]
fn a_second_way_is_one_restore_attempt_and_a_second_landing_stays() {
    let action = Action::new();
    let (state, registered) = action.register(APP).unwrap();
    state.send_at(100);
    action.changed(Change::Front(APP));
    action.desk.0.lock().unwrap().first_works = false;
    assert_eq!(action.run(&state, &registered), Effect::Restored);
    action.changed(Change::Front(APP));
    assert_eq!(action.desk.front(), Some(APP));
    assert_eq!(action.requests(), [(false, PERSON.0), (true, PERSON.0)]);
}

#[test]
fn unrelated_front_and_recycled_target_leave_focus_alone() {
    for front in [OTHER, Process(APP.0, APP.1 + 1)] {
        let action = Action::new();
        let (state, registered) = action.register(APP).unwrap();
        state.send_at(100);
        action.changed(Change::Front(front));
        assert_eq!(action.run(&state, &registered), Effect::None);
        assert!(action.requests().is_empty());
    }
}

#[test]
fn overlapping_actions_inherit_original_process_and_capture_time() {
    for person_input in [false, true] {
        let action = Action::new();
        let (first, first_reg) = action.register(APP).unwrap();
        first.send_at(100);
        action.changed(Change::Front(HELPER));
        action.desk.0.lock().unwrap().advance(50);
        let (second, second_reg) = action.register(OTHER).unwrap();
        assert_eq!(second.previous, PERSON);
        if person_input {
            // After the second action was registered, but before its first send.
            action.changed(Change::Click);
        }
        action.desk.0.lock().unwrap().advance(50);
        second.send_at(200);
        assert_eq!(second.captured_at, 100);
        action.changed(Change::Front(OTHER));
        assert_eq!(action.run(&first, &first_reg), Effect::None);
        let expected = if person_input {
            Effect::Landed
        } else {
            Effect::Restored
        };
        assert_eq!(action.run(&second, &second_reg), expected);
        assert_eq!(
            action.requests(),
            if person_input {
                vec![]
            } else {
                vec![(false, PERSON.0)]
            }
        );
    }
}

#[test]
fn overlapping_actions_do_not_inherit_without_quiet_coverage() {
    let action = Action::new();
    let (first, _first_reg) = action.register(APP).unwrap();
    first.send_at(100);
    action.changed(Change::Front(APP));
    action.changed(Change::Gap);
    assert!(action.register(OTHER).is_none());
}

#[test]
fn overlapping_actions_inherit_only_from_an_earlier_landing_without_a_recent_click() {
    for (age, can_inherit) in [(100, false), (2_500, true)] {
        let action = Action::new();
        let (first, _first_reg) = action.register(APP).unwrap();
        first.send_at(100);
        action.changed(Change::Click);
        action.desk.0.lock().unwrap().advance(age);
        action.changed(Change::Front(APP));
        let second = action.register(OTHER);
        assert_eq!(second.is_some(), can_inherit);
        if let Some((state, _registered)) = second {
            assert_eq!(state.previous, PERSON);
            assert_eq!(state.captured_at, 100);
        }
    }
}

#[test]
fn same_app_route_stop_shutdown_and_fronting_end_the_watch() {
    let stops: [fn(&Action, &RegisteredWatch); 5] = [
        |action: &Action, registered: &RegisteredWatch| {
            let done = Arc::clone(&registered.done);
            let stopped = &mut Vec::new();
            assert!(stop_live_for_app(
                action.lock.domain(),
                APP.0,
                None,
                capture_watch_generation(),
                stopped,
                &|| false
            ));
            assert!(Arc::ptr_eq(&done, &stopped[0]));
        },
        |action: &Action, _| {
            cancel_late_fronting_request(action.lock.domain(), (1, 0, u64::from(APP.0)))
        },
        |action: &Action, _| cancel_late_fronting_route(action.lock.domain(), 1, 0),
        |action: &Action, _| cancel_late_fronting_all(action.lock.domain()),
        |action: &Action, _| stop_background_for_fronting(action.lock.domain()),
    ];
    for stop in stops {
        let action = Action::new();
        let (state, registered) = action.register(APP).unwrap();
        assert!(
            action.register(APP).is_none(),
            "two watches cannot own the same target"
        );
        state.send_at(100);
        action.changed(Change::Front(APP));
        stop(&action, &registered);
        assert_eq!(action.run(&state, &registered), Effect::None);
        assert!(action.requests().is_empty());
    }
}

#[test]
fn closing_the_route_stops_only_watches_whose_request_has_not_answered() {
    for answered in [false, true] {
        let action = Action::new();
        let (state, registered) = action.register(APP).unwrap();
        state.send_at(100);
        state.answered.store(answered, Ordering::Release);
        cancel_late_fronting_route(action.lock.domain(), 1, 0);
        action.desk.0.lock().unwrap().advance(1_500);
        action.changed(Change::Front(APP));
        let expected = if answered {
            Effect::Restored
        } else {
            Effect::None
        };
        assert_eq!(
            action.run(&state, &registered),
            expected,
            "answered: {answered}"
        );
    }
}
