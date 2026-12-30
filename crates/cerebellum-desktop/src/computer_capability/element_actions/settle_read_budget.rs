use super::{settle_and_observe_view, PersonWatch};
use cerebellum_computer::app_state::session::AppStateSessions;
use cerebellum_computer::app_state::source::{
    AppStateReadError, AppStateSource, ElementValue, FixtureElementToken, RawAppState, RawElement,
    ReadBounds,
};
use cerebellum_computer::platform::ProcessGrant;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const CONVERSATION: &str = "settle-budget";
/// Longer than the 50 ms settle poll interval.
const SLOW_READ: Duration = Duration::from_millis(400);

fn window(token: u64, title: &str) -> RawElement {
    RawElement {
        handle: Arc::new(FixtureElementToken(token)),
        role: Some("AXWindow".into()),
        subrole: None,
        title: Some(title.into()),
        description: None,
        value_description: None,
        value: ElementValue::Absent,
        value_settable: false,
        selected: false,
        enabled: true,
        focused: false,
        offscreen: false,
        main_window: false,
        focused_window: false,
        expanded: None,
        menu_visible: false,
        closed_menu_children: 0,
        url: None,
        children: Vec::new(),
        unreadable_children: 0,
    }
}

fn tree(second_title: &str) -> RawAppState {
    RawAppState {
        roots: vec![window(1, "Documents"), window(2, second_title)],
        focused: None,
        unreadable_subtrees: 0,
        limits_hit: Default::default(),
    }
}

struct SlowApp {
    current: Mutex<RawAppState>,
    timeouts: Mutex<Vec<Duration>>,
}

impl AppStateSource for SlowApp {
    fn read_app_state(
        &self,
        _target: &ProcessGrant,
        bounds: ReadBounds,
    ) -> Result<RawAppState, AppStateReadError> {
        self.timeouts.lock().unwrap().push(bounds.timeout);
        let mut read = self.current.lock().unwrap().clone();
        if bounds.timeout < SLOW_READ {
            read.roots.truncate(1);
            read.limits_hit.time = true;
        }
        Ok(read)
    }
}

fn grant() -> ProcessGrant {
    ProcessGrant {
        pid: 77,
        bundle_identity: "com.example.slow".into(),
        process_generation_evidence: "generation-77".into(),
    }
}

/// The baseline holds the "Downloads" tree; the application now shows
/// "Applications" in its second window.
fn changed_app() -> (SlowApp, AppStateSessions) {
    let sessions = AppStateSessions::new();
    sessions.observe(CONVERSATION, &grant(), &tree("Downloads"));
    let app = SlowApp {
        current: Mutex::new(tree("Applications")),
        timeouts: Mutex::new(Vec::new()),
    };
    (app, sessions)
}

/// An action that did not front the application waits for its effect
/// with the ordinary read budget, so a slow application's whole tree is
/// read and shown, not the part a 50 ms poll reaches.
#[test]
fn an_unwatched_settle_reads_a_slow_application_whole() {
    let (app, sessions) = changed_app();
    let observed = settle_and_observe_view(
        &app,
        &sessions,
        CONVERSATION,
        &grant(),
        Duration::from_millis(200),
        None,
        PersonWatch::NotWatched,
        None,
        None,
    )
    .expect("the changed application is observed")
    .read;
    assert_eq!(
        *app.timeouts.lock().unwrap(),
        [ReadBounds::default().timeout],
        "an unwatched read keeps the ordinary read budget"
    );
    assert!(observed.complete, "the observed read is the whole tree");
    assert_eq!(observed.roots.len(), 2, "both windows are shown");
    assert!(
        !sessions.differs_from_baseline(CONVERSATION, &grant(), &tree("Applications")),
        "the whole new tree is the baseline"
    );
}

/// While the application is in front, a read is bounded by the time
/// left in the settle window. A read cut short by that bound is neither
/// shown nor adopted: the reply carries no diff and the earlier baseline
/// stays.
#[test]
fn a_watched_settle_adopts_nothing_from_a_read_cut_short() {
    let (app, sessions) = changed_app();
    let window = Duration::from_millis(200);
    let observed = settle_and_observe_view(
        &app,
        &sessions,
        CONVERSATION,
        &grant(),
        window,
        None,
        PersonWatch::Watched(&mut || false),
        None,
        None,
    );
    assert!(observed.is_none(), "a partial read is not shown");
    let timeouts = app.timeouts.lock().unwrap().clone();
    assert_eq!(timeouts.len(), 1, "the settle stopped at the partial read");
    assert!(
        // Not the ordinary four-second budget. The time left may reach
        // zero on a loaded host, which still cuts the read short.
        timeouts[0] <= window,
        "the read was bounded by the settle window: {timeouts:?}"
    );
    assert!(
        !sessions.differs_from_baseline(CONVERSATION, &grant(), &tree("Downloads")),
        "the earlier baseline is unchanged"
    );
}
