use std::collections::VecDeque;

use tokio::time::{sleep_until, Instant};

use super::message::{send_on, Message, Phone, KEY};
use super::*;
use crate::login_capture::vault::{BoxFuture, CookieVault, VaultReachError, VaultRoute};
use cerebellum_ability::permission_sentence::TableEntry;

const PROGRAM: &str = "ck-entorhinal";
const QUESTION: &str = "“ck-entorhinal” would like to access files in your Downloads folder.";
const OTHER: &str = "“Notes” would like to access files in your Downloads folder.";

fn seconds(seconds: u64) -> Duration {
    Duration::from_secs(seconds)
}

struct MacState {
    permitted: bool,
    process: Option<u32>,
    /// Whether starting the process works.
    startable: bool,
    /// How many watches the process still refuses.
    refusals: usize,
    table: bool,
    /// How often macOS's sentences were read.
    readings: usize,
    last_input: Instant,
    open: Vec<(u64, Option<String>)>,
    reports: Option<Reports>,
    starts: Vec<Instant>,
    watches: Vec<Instant>,
    looks: usize,
}

/// A Mac whose windows, process and person the test moves.
struct FakeMac(Mutex<MacState>);

impl FakeMac {
    fn new() -> Arc<Self> {
        Arc::new(Self(Mutex::new(MacState {
            permitted: true,
            process: Some(100),
            startable: true,
            refusals: 0,
            table: true,
            readings: 0,
            // Nobody has used it for a long time.
            last_input: Instant::now(),
            open: Vec::new(),
            reports: None,
            starts: Vec::new(),
            watches: Vec::new(),
            looks: 0,
        })))
    }

    fn state(&self) -> MutexGuard<'_, MacState> {
        self.0.lock().unwrap()
    }

    fn report(&self, report: Report) {
        let reports = self.state().reports.clone();
        if let Some(reports) = reports {
            reports(report);
        }
    }

    fn open(&self, window: u64, text: &str) {
        self.state().open.push((window, Some(text.into())));
        self.report(Report::Appeared {
            window,
            text: Some(text.into()),
        });
    }

    fn close(&self, window: u64) {
        self.state().open.retain(|(open, _)| *open != window);
        self.report(Report::Gone { window });
    }

    fn end_process(&self) {
        let windows = {
            let mut state = self.state();
            state.process = None;
            std::mem::take(&mut state.open)
        };
        for (window, _) in windows {
            self.report(Report::Gone { window });
        }
        self.report(Report::Ended);
        self.state().reports = None;
    }

    fn input_now(&self) {
        self.state().last_input = Instant::now();
    }
}

impl Desktop for FakeMac {
    fn permitted(&self) -> bool {
        let mut state = self.state();
        state.looks += 1;
        state.permitted
    }

    fn process(&self) -> Option<u32> {
        self.state().process
    }

    fn start_process(&self) {
        let mut state = self.state();
        state.starts.push(Instant::now());
        if state.startable {
            state.process = Some(100 + state.starts.len() as u32);
        }
    }

    fn watch(&self, process: u32, reports: Reports) -> Option<Watch> {
        let open = {
            let mut state = self.state();
            assert_eq!(state.process, Some(process));
            if state.refusals > 0 {
                state.refusals -= 1;
                return None;
            }
            state.watches.push(Instant::now());
            state.reports = Some(Arc::clone(&reports));
            state.open.clone()
        };
        for (window, text) in open {
            reports(Report::Appeared { window, text });
        }
        Some(Box::new(()))
    }

    fn idle(&self) -> Duration {
        self.state().last_input.elapsed()
    }

    fn sentences(&self) -> Option<PermissionSentences> {
        let table = {
            let mut state = self.state();
            state.readings += 1;
            state.table
        };
        table.then(|| {
            PermissionSentences::new(
                [TableEntry {
                    language: "en".into(),
                    key: "REQUEST_ACCESS_SERVICE_Downloads".into(),
                    sentence: "“%@” would like to access files in your Downloads folder.".into(),
                }],
                &[],
            )
        })
    }
}

#[derive(Clone, Copy)]
enum Answer {
    Taken,
    Failed,
    TakenAfter(Duration),
}

#[derive(Default)]
struct FakePhone {
    sent: Mutex<Vec<(Instant, Message)>>,
    /// Without an entry a message is taken at once.
    answers: Mutex<VecDeque<Answer>>,
}

impl Phone for FakePhone {
    fn send(&self, message: &Message) -> BoxFuture<'static, bool> {
        self.sent
            .lock()
            .unwrap()
            .push((Instant::now(), message.clone()));
        let answer = self.answers.lock().unwrap().pop_front();
        Box::pin(async move {
            match answer.unwrap_or(Answer::Taken) {
                Answer::Taken => true,
                Answer::Failed => false,
                Answer::TakenAfter(time) => {
                    tokio::time::sleep(time).await;
                    true
                }
            }
        })
    }
}

struct Test {
    mac: Arc<FakeMac>,
    phone: Arc<FakePhone>,
    notices: Arc<PermissionNotices>,
    began: Instant,
    running: tokio::task::JoinHandle<()>,
}

impl Drop for Test {
    fn drop(&mut self) {
        self.running.abort();
    }
}

impl Test {
    async fn with(notices: Arc<PermissionNotices>, change: impl FnOnce(&mut MacState)) -> Self {
        // The person has been away for an hour.
        let mac = FakeMac::new();
        tokio::time::advance(seconds(3600)).await;
        change(&mut mac.state());
        let phone = Arc::new(FakePhone::default());
        notices.set_enabled(true);
        let running = tokio::spawn(run(
            Arc::clone(&notices),
            Arc::clone(&mac) as Arc<dyn Desktop>,
            Arc::clone(&phone) as Arc<dyn Phone>,
        ));
        let mut test = Self {
            mac,
            phone,
            notices,
            began: Instant::now(),
            running,
        };
        test.settle().await;
        test.began = Instant::now();
        test
    }

    /// The watch runs, no window is open, and the start's own message is done.
    async fn watching() -> Self {
        let test = Self::with(Arc::default(), |_| {}).await;
        assert_eq!(test.taken(), ["resolve"]);
        test
    }

    /// Let everything happen that is due now. The clock stands still until
    /// all tasks wait.
    async fn settle(&self) {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    /// Just after so many seconds since the start of the test.
    async fn at(&self, after: u64) {
        sleep_until(self.began + seconds(after)).await;
        self.settle().await;
    }

    /// What was sent since the last call.
    fn sent(&self) -> Vec<Message> {
        std::mem::take(&mut *self.phone.sent.lock().unwrap())
            .into_iter()
            .map(|(_, message)| message)
            .collect()
    }

    /// The same, short: `post 7` for window 7, or `resolve`.
    fn taken(&self) -> Vec<String> {
        self.sent()
            .iter()
            .map(|message| match message {
                Message::Post { window, .. } => format!("post {window}"),
                Message::Resolve => "resolve".to_owned(),
            })
            .collect()
    }

    fn answer(&self, answers: impl IntoIterator<Item = Answer>) {
        self.phone.answers.lock().unwrap().extend(answers);
    }
}

#[tokio::test(start_paused = true)]
async fn a_question_that_waits_twenty_seconds_makes_one_notice() {
    let test = Test::watching().await;
    test.mac.open(1, QUESTION);
    test.at(19).await;
    assert!(test.taken().is_empty());
    test.at(21).await;
    let sent = test.sent();
    let [Message::Post { client_id, .. }] = &sent[..] else {
        panic!("one notice, not {sent:?}");
    };
    assert_eq!(client_id.len(), 32);
    assert_eq!(
        sent[0].request(),
        serde_json::json!({"method":"notice.post","params":{
            "title":"Your Mac asks for a permission",
            "body":"“ck-entorhinal” would like to access files in your Downloads folder. \
                    Answer it at the Mac. Work that needs it waits until then.",
            "severity":"urgent",
            "key":"os-permission:window",
            "client_id":client_id,
        }})
    );
    test.at(4000).await;
    assert!(test.taken().is_empty(), "never a second notice");
}

#[tokio::test(start_paused = true)]
async fn a_person_who_uses_the_mac_gets_no_notice_until_they_stop() {
    let test = Test::watching().await;
    test.mac.open(1, QUESTION);
    test.at(15).await;
    test.mac.input_now();
    test.at(30).await;
    assert!(test.taken().is_empty(), "five seconds without input");
    test.at(38).await;
    test.mac.input_now();
    test.at(50).await;
    assert!(test.taken().is_empty(), "two seconds without input");
    test.at(61).await;
    assert_eq!(test.taken(), ["post 1"]);
}

#[tokio::test(start_paused = true)]
async fn a_window_that_goes_away_before_that_makes_no_notice() {
    let test = Test::watching().await;
    test.mac.open(1, QUESTION);
    test.at(19).await;
    test.mac.close(1);
    test.at(4000).await;
    assert!(test.taken().is_empty());
}

#[tokio::test(start_paused = true)]
async fn the_notice_is_taken_back_once_when_the_window_is_gone() {
    let test = Test::watching().await;
    test.mac.open(1, QUESTION);
    test.at(100).await;
    assert_eq!(test.taken(), ["post 1"]);
    test.mac.close(1);
    test.settle().await;
    let sent = test.sent();
    assert_eq!(sent, [Message::Resolve]);
    assert_eq!(
        sent[0].request(),
        serde_json::json!({"method":"notice.resolve","params":{"key":"os-permission:window"}})
    );
    test.at(4000).await;
    assert!(test.taken().is_empty());
}

/// A second post under the open key would only change the first notice's text
/// and alert nobody.
#[tokio::test(start_paused = true)]
async fn the_next_window_is_posted_only_after_the_last_notice_was_taken_back() {
    for (answers, posted) in [
        (vec![Answer::Taken], 121),
        // Taken back late, but before the next window is due.
        (vec![Answer::TakenAfter(seconds(10))], 121),
        // The answer comes after the next window is due.
        (vec![Answer::TakenAfter(seconds(25))], 126),
        // Tried again after 30 seconds, and after another minute.
        (vec![Answer::Failed, Answer::Taken], 131),
        (vec![Answer::Failed, Answer::Failed, Answer::Taken], 191),
    ] {
        let test = Test::watching().await;
        test.mac.open(1, QUESTION);
        test.at(100).await;
        let first = test.sent();
        assert!(matches!(first[..], [Message::Post { window: 1, .. }]));
        let resolves = answers.len();
        test.answer(answers);
        test.mac.close(1);
        test.mac.open(2, OTHER);
        test.at(posted - 2).await;
        // Something else happens meanwhile, so that everything is decided anew.
        test.mac.open(3, "Disk not ejected properly");
        test.settle().await;
        assert!(!test
            .phone
            .sent
            .lock()
            .unwrap()
            .iter()
            .any(|(_, message)| matches!(message, Message::Post { .. })));
        test.at(posted).await;
        let sent = test.sent();
        assert_eq!(sent.len(), resolves + 1, "{sent:?}");
        assert!(sent[..resolves]
            .iter()
            .all(|message| *message == Message::Resolve));
        let (
            Message::Post { client_id, .. },
            Message::Post {
                window: 2,
                client_id: next,
                ..
            },
        ) = (&first[0], &sent[resolves])
        else {
            panic!("the next window was not posted: {sent:?}");
        };
        assert_ne!(client_id, next, "each window has its own id");
    }
}

/// Agent Coordination can be away for longer than one pause, and the window waits
/// until somebody answers it.
#[tokio::test(start_paused = true)]
async fn a_notice_is_tried_again_with_the_same_id_as_long_as_the_window_is_open() {
    let test = Test::watching().await;
    test.answer([Answer::Failed; 7]);
    test.mac.open(1, QUESTION);
    test.at(21).await;
    let first = test.sent();
    assert_eq!(first.len(), 1);
    // After 30 seconds, one minute, two minutes, and then every five minutes.
    for tried in [50, 110, 230, 530, 830, 1130, 1430] {
        test.at(tried - 1).await;
        assert!(test.taken().is_empty(), "before {tried}");
        test.at(tried + 1).await;
        assert_eq!(test.sent(), first, "at {tried}");
    }
    // The last one was taken.
    test.at(9000).await;
    assert!(test.taken().is_empty());
    test.mac.close(1);
    test.settle().await;
    assert_eq!(test.taken(), ["resolve"]);
}

#[tokio::test(start_paused = true)]
async fn another_try_waits_while_the_person_is_back() {
    let test = Test::watching().await;
    test.answer([Answer::Failed]);
    test.mac.open(1, QUESTION);
    test.at(45).await;
    assert_eq!(test.taken(), ["post 1"]);
    test.mac.input_now();
    test.at(69).await;
    assert!(test.taken().is_empty(), "five seconds without input");
    test.at(71).await;
    assert_eq!(test.taken(), ["post 1"]);
}

/// Without a window nobody waits for this message, so it isn't tried for ever.
/// The next window asks for it again: under a key that is still open its notice
/// would alert nobody.
#[tokio::test(start_paused = true)]
async fn a_notice_that_cannot_be_taken_back_is_left_until_the_next_window() {
    let test = Test::watching().await;
    test.mac.open(1, QUESTION);
    test.at(100).await;
    assert_eq!(test.taken(), ["post 1"]);
    test.answer([Answer::Failed; 5]);
    test.mac.close(1);
    test.at(4000).await;
    assert_eq!(test.taken(), ["resolve"; 5]);
    test.at(40_000).await;
    assert!(test.taken().is_empty(), "a timer without a window");

    test.answer([Answer::Failed]);
    test.mac.open(2, OTHER);
    test.at(40_021).await;
    assert_eq!(test.taken(), ["resolve"]);
    test.at(40_051).await;
    assert_eq!(test.taken(), ["resolve", "post 2"]);
}

#[tokio::test(start_paused = true)]
async fn no_second_try_for_a_window_that_is_gone() {
    let test = Test::watching().await;
    test.answer([Answer::Failed]);
    test.mac.open(1, QUESTION);
    test.at(21).await;
    assert_eq!(test.taken(), ["post 1"]);
    test.mac.close(1);
    test.at(4000).await;
    assert_eq!(test.taken(), ["resolve"]);
}

#[tokio::test(start_paused = true)]
async fn a_start_takes_back_the_notice_of_the_last_run_when_no_window_is_open() {
    let test = Test::with(Arc::default(), |mac| {
        mac.open.push((7, Some(QUESTION.into())));
    })
    .await;
    assert!(test.taken().is_empty(), "the window is still open");
    test.at(19).await;
    assert!(test.taken().is_empty());
    // An open notice would only change its text, so it goes first.
    test.at(21).await;
    assert_eq!(test.taken(), ["resolve", "post 7"]);
    test.mac.close(7);
    test.settle().await;
    assert_eq!(test.taken(), ["resolve"]);

    // A window of another program is no question.
    let test = Test::with(Arc::default(), |mac| {
        mac.open.push((7, Some("Disk not ejected properly".into())));
    })
    .await;
    assert_eq!(test.taken(), ["resolve"]);
    test.at(4000).await;
    assert!(test.taken().is_empty());
}

#[tokio::test(start_paused = true)]
async fn the_setting_stops_notices_and_takes_an_open_one_back() {
    let test = Test::watching().await;
    test.notices.set_enabled(false);
    test.mac.open(1, QUESTION);
    test.at(100).await;
    assert!(test.taken().is_empty());
    assert_eq!(test.notices.open_questions().len(), 1);
    test.notices.set_enabled(true);
    test.settle().await;
    assert_eq!(test.taken(), ["post 1"]);
    test.notices.set_enabled(false);
    test.settle().await;
    assert_eq!(test.taken(), ["resolve"]);
}

#[tokio::test(start_paused = true)]
async fn the_process_is_started_when_it_is_not_there_and_the_watch_tried_again() {
    let test = Test::with(Arc::default(), |mac| {
        mac.process = None;
        mac.refusals = 2;
    })
    .await;
    test.at(5).await;
    assert_eq!(test.mac.state().starts.len(), 1);
    assert_eq!(test.mac.state().watches.len(), 1);
    assert_eq!(test.taken(), ["resolve"]);
}

#[tokio::test(start_paused = true)]
async fn a_new_process_is_watched_and_the_old_notice_taken_back() {
    let test = Test::watching().await;
    test.mac.open(1, QUESTION);
    test.at(100).await;
    assert_eq!(test.taken(), ["post 1"]);
    test.mac.end_process();
    test.settle().await;
    assert_eq!(test.taken(), ["resolve"]);
    assert!(test.notices.open_questions().is_empty());
    assert_eq!(test.mac.state().starts.len(), 1);
    test.mac.open(2, OTHER);
    test.at(130).await;
    assert_eq!(test.taken(), ["post 2"]);

    // It ends again and again: at most one start a minute.
    for _ in 0..200 {
        test.mac.end_process();
        tokio::time::sleep(seconds(3)).await;
    }
    let state = test.mac.state();
    assert!(state.starts.len() > 3, "{:?}", state.starts.len());
    assert!(state
        .starts
        .windows(2)
        .all(|pair| pair[1] - pair[0] >= seconds(60)));
}

#[tokio::test(start_paused = true)]
async fn a_process_that_fails_to_start_is_retried_every_ten_minutes() {
    let test = Test::with(Arc::default(), |mac| {
        mac.process = None;
        mac.startable = false;
    })
    .await;
    test.at(300).await;
    let looks = test.mac.state().looks;
    assert_eq!(test.mac.state().starts.len(), 5);
    test.at(830).await;
    assert_eq!(
        test.mac.state().looks,
        looks,
        "no quick retries after five failures"
    );
    test.mac.state().startable = true;
    test.at(860).await;
    assert_eq!(test.mac.state().watches.len(), 1);
}

#[tokio::test(start_paused = true)]
async fn the_watch_starts_by_itself_after_accessibility_is_allowed() {
    let test = Test::with(Arc::default(), |mac| mac.permitted = false).await;
    test.at(599).await;
    {
        let state = test.mac.state();
        assert_eq!(state.looks, 1, "it is not asked again and again");
        assert!(state.starts.is_empty() && state.watches.is_empty());
    }
    assert!(test.taken().is_empty());
    // Nothing opens the permissions page or otherwise prompts a retry.
    test.mac.state().permitted = true;
    test.at(601).await;
    assert_eq!(test.mac.state().watches.len(), 1);
    assert_eq!(test.taken(), ["resolve"]);
}

#[tokio::test(start_paused = true)]
async fn without_macos_table_there_is_no_notice() {
    let test = Test::with(Arc::default(), |mac| mac.table = false).await;
    test.taken();
    test.mac.open(1, QUESTION);
    test.at(100).await;
    assert!(test.taken().is_empty() && test.notices.open_questions().is_empty());
    // It can be read by now.
    test.mac.state().table = true;
    test.mac.close(1);
    test.mac.open(2, OTHER);
    test.at(121).await;
    assert_eq!(test.taken(), ["post 2"]);
}

/// The window can be the sign that macOS's permission checks stand still, and then
/// no file can be opened any more.
#[tokio::test(start_paused = true)]
async fn macos_table_is_read_before_there_is_a_window_and_only_once() {
    let test = Test::watching().await;
    assert_eq!(test.mac.state().readings, 1);
    test.mac.state().table = false;
    test.mac.open(1, QUESTION);
    test.at(21).await;
    assert_eq!(test.taken(), ["post 1"]);
    test.mac.end_process();
    test.at(100).await;
    assert_eq!(test.mac.state().readings, 1);

    // Nobody reads it where there will be no watch.
    let test = Test::with(Arc::default(), |mac| mac.permitted = false).await;
    test.at(100).await;
    assert_eq!(test.mac.state().readings, 0);
}

#[tokio::test(start_paused = true)]
async fn the_open_questions_name_the_program_the_sentence_and_the_time() {
    let test = Test::watching().await;
    let before = crate::wall_clock_ms();
    test.mac.open(1, QUESTION);
    test.settle().await;
    let open = serde_json::to_value(test.notices.open_questions()).unwrap();
    let since = open[0]["since_ms"].as_u64().unwrap();
    assert!((before..=crate::wall_clock_ms()).contains(&since));
    assert_eq!(
        open,
        serde_json::json!([{"program":PROGRAM,"sentence":QUESTION,"since_ms":since}])
    );
    test.mac.close(1);
    test.settle().await;
    assert!(test.notices.open_questions().is_empty());
}

/// Plants a text in windows that are no permission windows, and in the name of
/// a program, and looks for it in everything that leaves this part.
#[tokio::test(start_paused = true)]
async fn no_text_of_an_unknown_window_gets_out() {
    const PLANTED: &str = "planted-window-text";
    #[cfg(all(permission_notice_reviewed, not(target_os = "macos")))]
    let planes = crate::isolated_test_planes(&Arc::new(crate::HealthState::new()));
    #[cfg(all(permission_notice_reviewed, not(target_os = "macos")))]
    let notices = Arc::clone(&planes.permission_notices);
    #[cfg(not(all(permission_notice_reviewed, not(target_os = "macos"))))]
    let notices = Arc::<PermissionNotices>::default();

    let test = Test::with(notices, |_| {}).await;
    let hidden = "x".repeat(80);
    for (window, text) in [
        (1, PLANTED.to_owned()),
        (2, format!("“{PLANTED}” wants your password.")),
        (3, format!("{QUESTION} {PLANTED}")),
        (4, format!("{PLANTED} {QUESTION}")),
        // Only the first 64 characters of a name are passed on.
        (
            5,
            format!("“{hidden}{PLANTED}” would like to access files in your Downloads folder."),
        ),
    ] {
        test.mac.open(window, &text);
    }
    test.at(100).await;
    let mut out = serde_json::to_string(&test.notices.open_questions()).unwrap();
    assert!(
        out.contains(&"x".repeat(60)),
        "the last window is a question"
    );
    test.mac.close(5);
    test.at(200).await;
    let sent = test.sent();
    assert_eq!(sent.len(), 3, "{sent:?}");
    for message in sent {
        out.push_str(&message.request().to_string());
    }
    #[cfg(all(permission_notice_reviewed, not(target_os = "macos")))]
    {
        let health = crate::control::health_report(&planes.health, &planes.routes, Some(&planes));
        out.push_str(&serde_json::to_string(&health).unwrap());
    }
    // No digits here: the ids in this text are random hexadecimal numbers.
    assert!(
        !out.contains("planted") && !out.contains("window-text"),
        "{out}"
    );
}

type Call = Result<Vec<u8>, VaultReachError>;

/// Agent Coordination with one prepared answer, and what it was sent.
struct Route {
    answer: Mutex<Option<Call>>,
    requests: Arc<Mutex<Vec<Vec<u8>>>>,
}

impl CookieVault for Route {
    fn open(&self) -> BoxFuture<'_, Result<Box<dyn VaultRoute>, VaultReachError>> {
        Box::pin(async {
            let answer = self.answer.lock().unwrap().take();
            answer
                .ok_or(VaultReachError::Unreachable)
                .map(|answer| Box::new(OpenRoute(Some(answer), Arc::clone(&self.requests))) as _)
        })
    }
}

struct OpenRoute(Option<Call>, Arc<Mutex<Vec<Vec<u8>>>>);

impl VaultRoute for OpenRoute {
    fn call<'a>(&'a mut self, request: &'a [u8]) -> BoxFuture<'a, Call> {
        self.1.lock().unwrap().push(request.to_vec());
        let answer = self.0.take().expect("one message for each route");
        Box::pin(async move { answer })
    }
}

/// The answers are those of Agent Coordination's published samples.
#[tokio::test]
async fn an_answer_counts_as_taken_only_when_it_says_so() {
    let post = Message::Post {
        window: 1,
        client_id: "id".into(),
        sentence: QUESTION.into(),
    };
    let body = |text: &str| Some(Ok(text.as_bytes().to_vec()));
    let refused = |code: &str| {
        Some(Err(VaultReachError::CallFailed {
            code: Some(code.into()),
        }))
    };
    for (name, answer, posted, resolved) in [
        (
            "posted",
            body(
                r#"{"result":{"deliveredSeverity":"urgent","id":1,"outcome":"created","rateLimited":"none"}}"#,
            ),
            true,
            true,
        ),
        (
            "resolved",
            body(r#"{"result":{"id":1,"resolution":null,"state":"resolved"}}"#),
            true,
            true,
        ),
        (
            "no such notice",
            body(r#"{"error":{"code":"notice.not_found","message":"m"}}"#),
            false,
            true,
        ),
        (
            "no such notice, as an error frame",
            refused("notice.not_found"),
            false,
            true,
        ),
        (
            "refused",
            body(r#"{"error":{"code":"notice.module_principal_refused","message":"m"}}"#),
            false,
            false,
        ),
        ("not ready", refused("not_ready"), false, false),
        (
            "closed",
            Some(Err(VaultReachError::CallFailed { code: None })),
            false,
            false,
        ),
        ("nonsense", body("nonsense"), false, false),
        ("nobody there", None, false, false),
    ] {
        for (message, taken) in [(&post, posted), (&Message::Resolve, resolved)] {
            let route = Route {
                answer: Mutex::new(answer.clone()),
                requests: Arc::default(),
            };
            assert_eq!(send_on(&route, message).await, taken, "{name}: {message:?}");
            let requests = route.requests.lock().unwrap();
            assert_eq!(requests.len(), usize::from(answer.is_some()), "{name}");
            for request in requests.iter() {
                let request: serde_json::Value = serde_json::from_slice(request).unwrap();
                assert_eq!(request, message.request());
                assert_eq!(request["params"]["key"], KEY);
            }
        }
    }
}
