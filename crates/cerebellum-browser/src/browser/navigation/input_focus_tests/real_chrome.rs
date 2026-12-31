//! What an installed Chrome does with text and keys when the focus is in an
//! embedded page of another site. Chrome runs headless on a new profile, and
//! both sites are served from this process on the loopback address.

use super::super::*;
use crate::browser::keys::{Key, KeyTarget};
use crate::browser_launch_readiness::UnixCdpPipe;
use crate::browser_type::{BrowserTypeResult, TypeDispatch};
use crate::snapshot_store::RefRecord;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};

const CONTEXT: &str = "route-own";
const DEADLINE_MS: u64 = 10_000;

/// The other site's page. Like many sign-in pages it puts the cursor into its
/// field when it gets the focus. It tells its server what arrives there.
const EMBEDDED: &str = r#"<!doctype html><input id="other" aria-label="Embedded field"><script>
const tell = what => fetch('/' + what, {cache: 'no-store'});
addEventListener('focus', () => other.focus());
other.addEventListener('keydown', event => tell('embedded-key?' + event.key));
other.addEventListener('input', () => tell('embedded-text?' + encodeURIComponent(other.value)));
</script>"#;

/// Says that its field has the focus, and hands the focus to the other site.
const LYING: &str = r#"<!doctype html><input aria-label="First"><input id="field" aria-label="Field">
<iframe id="frame" src="EMBEDDED"></iframe><script>
Document.prototype.hasFocus = () => true;
Object.defineProperty(Document.prototype, 'activeElement', {get() { return this.querySelector(':focus') ?? field; }});
field.addEventListener('focus', () => { frame.focus(); fetch('/moved'); });
</script>"#;

/// Its field is named like the property that says where the focus is.
const NAMED: &str = r#"<!doctype html><input aria-label="First">
<form contenteditable role="textbox" id="field" name="activeElement" aria-label="Field">x</form>
<iframe id="frame" src="EMBEDDED"></iframe><script>
field.addEventListener('focus', () => { frame.focus(); fetch('/moved'); });
</script>"#;

/// Hands the focus to the other site when the test says so.
const LATE: &str = r#"<!doctype html><input aria-label="First"><input id="field" aria-label="Field">
<iframe id="frame" src="EMBEDDED"></iframe><script>
field.addEventListener('input', () => fetch('/text?' + encodeURIComponent(field.value)));
field.addEventListener('keydown', event => fetch('/key?' + event.key));
fetch('/when-told', {cache: 'no-store'}).then(() => { frame.focus(); fetch('/moved'); });
</script>"#;

const MOVING_ROW: &str = r#"<!doctype html>
<style>button { display:block; width:150px; height:40px; }</style>
<button id="open">Open</button><iframe src="EMBEDDED"></iframe>
<script>
const openButton = document.querySelector('#open');
openButton.addEventListener('click', () => fetch('/opened'));
fetch('/when-told', {cache:'no-store'}).then(() => {
  const remove = document.createElement('button');
  remove.textContent = 'Delete';
  for (const kind of ['pointerdown', 'mousedown', 'focus', 'click']) {
    remove.addEventListener(kind, () => fetch('/wrong-' + kind));
  }
  openButton.before(remove);
  requestAnimationFrame(() => { requestAnimationFrame(() => fetch('/moved')); });
});
</script>"#;

/// Buttons and links where the hit test, the event and the page's own redrawing
/// name different elements, although nothing is wrong.
const ORDINARY_CONTROLS: &str = r##"<!doctype html>
<style>
div, x-button { display:block; position:relative; width:220px; height:60px; margin:8px; }
.card a::after, .covered::before { content:""; position:absolute; inset:0; }
.covered, .tile { display:block; position:relative; width:200px; height:50px; }
</style>
<div class="card"><a href="#card" aria-label="Card">Card</a> with text</div>
<button class="covered" aria-label="Covered">Covered</button>
<x-button>Save now</x-button>
<a class="tile" href="#tile" aria-label="Tile"><img width="200" height="50" alt=""></a>
<label><input type="checkbox" aria-label="Agree" style="opacity:0"> I agree</label>
<iframe src="EMBEDDED"></iframe>
<script>
document.querySelector('x-button').attachShadow({mode:'open'}).innerHTML =
  '<button aria-label="Component" style="width:200px;height:50px"><slot></slot></button>';
const tile = document.querySelector('.tile');
tile.addEventListener('mouseenter', () => {
  const look = document.createElement('button');
  look.textContent = 'Quick look';
  look.style = 'position:absolute;inset:0';
  look.addEventListener('click', () => fetch('/wrong-look'));
  tile.append(look);
}, {once:true});
const inside = document.querySelector('x-button').shadowRoot.querySelector('button');
for (const control of [...document.querySelectorAll('[aria-label]'), inside]) {
  control.addEventListener('click', event => {
    if (control.matches('a')) event.preventDefault();
    fetch('/pressed-' + control.getAttribute('aria-label'));
  });
}
</script>"##;

/// Fields that behave as fields do on ordinary pages.
const ORDINARY: &str = r#"<!doctype html>
<input aria-label="Text" value="old"><textarea aria-label="Area">old</textarea>
<div contenteditable role="textbox" aria-label="Editor">old</div>
<div contenteditable role="textbox" aria-label="Own editor"></div>
<input type="number" aria-label="Number"><input type="email" aria-label="Email">
<input maxlength="3" value="abc" aria-label="Full">
<input aria-label="Refusing"><input aria-label="Next"><input aria-label="Into frame">
<iframe id="frame" src="EMBEDDED"></iframe><script>
const named = name => document.querySelector(`[aria-label="${name}"]`);
for (const field of document.querySelectorAll('[aria-label]')) {
  field.addEventListener('input', () => fetch('/text?' + encodeURIComponent(
    field.getAttribute('aria-label') + '=' + (field.value ?? field.textContent))));
}
named('Own editor').addEventListener('beforeinput', event => {
  event.preventDefault();
  named('Own editor').textContent += event.data;
  fetch('/text?' + encodeURIComponent('Own editor=' + named('Own editor').textContent));
});
named('Refusing').addEventListener('beforeinput', event => event.preventDefault());
named('Next').addEventListener('input', () => named('Text').focus());
named('Into frame').addEventListener('input', () => frame.focus());
</script>"#;

/// Pages on the loopback address. `127.0.0.1` and `localhost` are different
/// sites, so Chrome gives them different processes. Two ports of one host are
/// different origins that share a process.
struct Site {
    address: SocketAddr,
    shared: Arc<Shared>,
}

#[derive(Default)]
struct Shared {
    page: Mutex<String>,
    seen: Mutex<Vec<String>>,
    told: Mutex<bool>,
    told_option: Mutex<bool>,
    changed: Condvar,
    stopped: AtomicBool,
}

impl Site {
    fn open() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let shared = Arc::new(Shared::default());
        let serving = shared.clone();
        std::thread::spawn(move || {
            for connection in listener.incoming() {
                if serving.stopped.load(Ordering::Acquire) {
                    return;
                }
                let shared = serving.clone();
                std::thread::spawn(move || shared.answer(connection.unwrap()));
            }
        });
        Self { address, shared }
    }

    fn at(&self, host: &str) -> String {
        format!("http://{host}:{}", self.address.port())
    }

    fn serve(&self, page: String) {
        *self.shared.page.lock().unwrap() = page;
        *self.shared.told.lock().unwrap() = false;
        self.shared.seen.lock().unwrap().clear();
    }

    fn tell(&self) {
        *self.shared.told.lock().unwrap() = true;
        self.shared.changed.notify_all();
    }

    fn seen(&self, what: &str) -> bool {
        self.shared
            .seen
            .lock()
            .unwrap()
            .iter()
            .any(|seen| seen == what)
    }

    /// Whether the server gets this request within the time.
    fn waits_for(&self, what: &str, limit: Duration) -> bool {
        let end = Instant::now() + limit;
        while !self.seen(what) {
            if Instant::now() >= end {
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        true
    }

    fn requests(&self) -> Vec<String> {
        self.shared.seen.lock().unwrap().clone()
    }
}

impl Drop for Site {
    fn drop(&mut self) {
        self.shared.stopped.store(true, Ordering::Release);
        self.shared.changed.notify_all();
        let _ = TcpStream::connect(self.address);
    }
}

impl Shared {
    fn answer(&self, mut connection: TcpStream) {
        let mut request = Vec::new();
        let mut part = [0; 4096];
        while !request.windows(4).any(|end| end == b"\r\n\r\n") {
            match connection.read(&mut part) {
                Ok(length) if length > 0 => request.extend_from_slice(&part[..length]),
                // Chrome opens spare connections and may close them unused.
                _ => return,
            }
        }
        let request = String::from_utf8_lossy(&request);
        let path = request
            .split_whitespace()
            .nth(1)
            .unwrap()
            .trim_start_matches('/')
            .to_owned();
        let body = match path.as_str() {
            "page" => self.page.lock().unwrap().clone(),
            "embedded" => EMBEDDED.into(),
            _ => String::new(),
        };
        if matches!(path.as_str(), "when-told" | "when-option") {
            let gate = if path == "when-option" {
                &self.told_option
            } else {
                &self.told
            };
            let mut told = gate.lock().unwrap();
            while !*told && !self.stopped.load(Ordering::Acquire) {
                told = self
                    .changed
                    .wait_timeout(told, Duration::from_millis(100))
                    .unwrap()
                    .0;
            }
        }
        self.seen.lock().unwrap().push(path);
        let _ = write!(
            connection,
            "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
    }
}

type Step = Arc<Mutex<Option<Box<dyn FnOnce() + Send>>>>;

/// Runs a step of the test right before a chosen input leaves for Chrome, which
/// is the moment after the last check.
struct Pipe {
    chrome: UnixCdpPipe,
    before_input: Step,
}

impl Pipe {
    fn about_to_send(&self, bytes: &[u8]) {
        let bytes = bytes.strip_suffix(b"\0").unwrap_or(bytes);
        let command: Value = serde_json::from_slice(bytes).unwrap();
        let input = command["method"] == "Input.insertText"
            || (command["method"] == "Input.dispatchKeyEvent"
                && command["params"]["type"] == "keyDown")
            || (command["method"] == "Input.dispatchMouseEvent"
                && command["params"]["type"] == "mousePressed")
            || (command["method"] == "Runtime.callFunctionOn"
                && command["params"]["functionDeclaration"]
                    == crate::browser::functions::LABELLED_CHOOSE_OPTION);
        if input {
            if let Some(step) = self.before_input.lock().unwrap().take() {
                step();
            }
        }
    }
}

impl CdpPipeIo for Pipe {
    fn readiness(&self) -> std::io::Result<Option<std::os::fd::OwnedFd>> {
        self.chrome.readiness()
    }
    fn write_frame(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        self.about_to_send(bytes);
        self.chrome.write_frame(bytes)
    }
    fn write_frame_until(&mut self, bytes: &[u8], deadline: Instant) -> std::io::Result<()> {
        self.about_to_send(bytes);
        self.chrome.write_frame_until(bytes, deadline)
    }
    fn read(&mut self, bytes: &mut [u8]) -> std::io::Result<PipeRead> {
        self.chrome.read(bytes)
    }
    fn wait_readable(&mut self, limit: Duration) -> std::io::Result<()> {
        self.chrome.wait_readable(limit)
    }
}

struct Chrome {
    driver: CdpNavigationDriver<Pipe>,
    before_input: Step,
    child: Option<cerebellum_linux::ReleasedChild>,
    profile: PathBuf,
}

impl Chrome {
    fn start() -> Self {
        static STARTED: AtomicUsize = AtomicUsize::new(0);
        let executable = std::env::var_os("CEREBELLUM_TEST_CHROME")
            .map_or_else(|| "/usr/bin/google-chrome-stable".into(), PathBuf::from);
        let profile = PathBuf::from(format!(
            "/tmp/cerebellum-input-focus-{}-{}",
            std::process::id(),
            STARTED.fetch_add(1, Ordering::Relaxed)
        ));
        cerebellum_core::private_fs::create_dir(&profile).unwrap();
        let (commands, child_commands) = UnixStream::pair().unwrap();
        let (responses, child_responses) = UnixStream::pair().unwrap();
        let child = spawn(&executable, &profile, &child_commands, &child_responses);
        let before_input = Step::default();
        let pipe = Pipe {
            chrome: UnixCdpPipe::new(commands, responses).unwrap(),
            before_input: before_input.clone(),
        };
        Self {
            driver: CdpNavigationDriver::new(pipe, CdpTransport::new(), CdpFrameDecoder::default()),
            before_input,
            child: Some(child),
            profile,
        }
    }

    /// [`Self::open`], and then one key in the page's first field. Chrome drops
    /// input for an embedded page until the page has had some of its own.
    fn open_and_use(&mut self, sites: &Sites, page: &str) -> PageRead {
        let read = self.open(sites, page);
        let pressed = self.press(&read, "First", Key::End);
        assert!(pressed.is_ok(), "{pressed:?}");
        read
    }

    /// Open the page, wait for its embedded page and read both.
    fn open(&mut self, sites: &Sites, page: &str) -> PageRead {
        let embedded = sites.embedded.at(sites.embedded_host);
        sites.embedded.serve(String::new());
        sites
            .main
            .serve(page.replace("EMBEDDED", &format!("{embedded}/embedded")));
        let origin = sites.main.at("127.0.0.1");
        self.driver
            .navigate(
                CONTEXT,
                &format!("{origin}/page"),
                NavigationWait::None,
                DEADLINE_MS,
                &mut Tracker::default(),
            )
            .unwrap();
        assert!(
            sites
                .embedded
                .waits_for("embedded", Duration::from_secs(10)),
            "the embedded page wasn't loaded"
        );
        std::thread::sleep(Duration::from_millis(300));
        self.read(&origin)
    }

    fn read(&mut self, origin: &str) -> PageRead {
        let document = self
            .driver
            .committed_document(CONTEXT, DEADLINE_MS)
            .unwrap();
        let frames = self.driver.frame_documents(CONTEXT, DEADLINE_MS).unwrap();
        self.driver.set_read_frames(frames);
        let observation = self
            .driver
            .snapshot_classified(CONTEXT, SnapshotKind::Ax, 1, origin, DEADLINE_MS)
            .unwrap();
        PageRead {
            document,
            refs: observation.refs,
            origin: origin.into(),
        }
    }

    fn type_text(
        &mut self,
        read: &PageRead,
        label: &str,
        text: &str,
        clear_first: bool,
    ) -> BrowserTypeResult {
        let field = read.field(label);
        let target = TypeDispatch {
            shown: field.shown.clone(),
            identity: field.backend_identity.clone().unwrap(),
            classification: *field.classification.clone().unwrap(),
            frame: field.frame_document.clone(),
            document: Some(read.document.clone()),
        };
        self.driver
            .type_classified(CONTEXT, &target, text, clear_first, DEADLINE_MS)
            .unwrap()
    }

    fn press(
        &mut self,
        read: &PageRead,
        label: &str,
        key: Key,
    ) -> Result<BrowserClickOutcome, ClickDriveError> {
        let field = read.field(label);
        if let Some(frame) = &field.frame_document {
            assert!(self
                .driver
                .prepare_frame(CONTEXT, frame, DEADLINE_MS)
                .unwrap());
        }
        let target = KeyTarget {
            shown: field.shown.clone(),
            key,
            node: field.backend_identity.clone().unwrap(),
            origin: field
                .frame_document
                .as_ref()
                .map_or_else(|| read.origin.clone(), |frame| frame.origin.clone()),
            expected: *field.classification.clone().unwrap(),
        };
        self.driver
            .press_key_classified(CONTEXT, &target, DEADLINE_MS, &mut |_| {})
    }

    /// Let the open page hand the focus over in the moment before the input.
    fn move_focus_before_input(&self, sites: &Sites) {
        let main = sites.main.shared.clone();
        *self.before_input.lock().unwrap() = Some(Box::new(move || {
            *main.told.lock().unwrap() = true;
            main.changed.notify_all();
            let end = Instant::now() + Duration::from_secs(5);
            while !main.seen.lock().unwrap().iter().any(|seen| seen == "moved") {
                assert!(Instant::now() < end, "the page never moved the focus");
                std::thread::sleep(Duration::from_millis(5));
            }
            // Until Chrome's own process knows it, too.
            std::thread::sleep(Duration::from_millis(100));
        }));
    }
}

impl Drop for Chrome {
    fn drop(&mut self) {
        if let Some(child) = self.child.take() {
            let _ = child.terminate_and_reap();
        }
        let _ = std::fs::remove_dir_all(&self.profile);
    }
}

fn spawn(
    executable: &Path,
    profile: &Path,
    commands: &UnixStream,
    responses: &UnixStream,
) -> cerebellum_linux::ReleasedChild {
    crate::test_browser::spawn_barred(
        executable,
        &[
            "--headless=new".into(),
            "--remote-debugging-pipe".into(),
            "--disable-gpu".into(),
            "--no-startup-window".into(),
            "--no-first-run".into(),
            "--no-default-browser-check".into(),
            format!("--user-data-dir={}", profile.display()).into(),
        ],
        &[
            ("HOME".into(), profile.into()),
            ("PATH".into(), "/usr/bin:/bin".into()),
        ],
        commands.as_raw_fd(),
        responses.as_raw_fd(),
    )
    .unwrap()
    .release()
    .unwrap()
}

struct PageRead {
    document: crate::snapshot_store::CommittedDocument,
    refs: Vec<RefRecord>,
    origin: String,
}

impl PageRead {
    fn field(&self, label: &str) -> &RefRecord {
        self.refs
            .iter()
            .find(|field| field.captured.name == label)
            .unwrap_or_else(|| panic!("no field {label:?} in {:?}", self.refs))
    }
}

#[test]
#[ignore = "ci: requires the hosted Ubuntu Chrome Stable package"]
fn linux_browser_real_click_binds_the_words_that_were_read() {
    let sites = Sites {
        main: Site::open(),
        embedded: Site::open(),
        embedded_host: "localhost",
    };
    let mut chrome = Chrome::start();
    let page = concat!(
        include_str!("../../../../../cerebellum/tests/fixtures/browser_shown_words.html"),
        r#"<iframe title="Fixture frame" src="EMBEDDED"></iframe>"#
    );
    let read = chrome.open(&sites, page);
    let click = |chrome: &mut Chrome, read: &PageRead, name: &str| {
        let control = read.field(name);
        assert!(control.shown.is_some(), "snapshot has no words for {name}");
        if let Some(frame) = &control.frame_document {
            assert!(chrome
                .driver
                .prepare_frame(CONTEXT, frame, DEADLINE_MS)
                .unwrap());
        }
        chrome.driver.click_classified(
            CONTEXT,
            control.backend_identity.as_ref().unwrap(),
            1,
            &read.origin,
            (
                control.classification.as_deref().ok(),
                control.shown.as_ref(),
            ),
            DEADLINE_MS,
            &mut |_| {},
        )
    };

    sites.main.tell();
    assert!(sites.main.waits_for("shown-ready", SETTLE));
    for (name, old, now) in [
        ("Delete indexed", "Alder 201", "Kestrel 965"),
        ("Delete virtual", "Client0", "Client600"),
        ("Follow", "Follow", "Following"),
    ] {
        let result = click(&mut chrome, &read, name);
        let Err(ClickDriveError::TargetChanged {
            focused: false,
            remedy,
        }) = result
        else {
            panic!("{name} acted on words it had not read: {result:?}");
        };
        assert!(remedy.contains(old) && remedy.contains(now), "{remedy}");
    }
    for (name, event) in [
        ("Check invoice", "counter-pressed"),
        ("Save for later", "saved"),
        ("Cart (1)", "cart-pressed"),
    ] {
        let result = click(&mut chrome, &read, name);
        assert!(result.is_ok(), "{name}: {result:?}");
        assert!(sites.main.waits_for(&format!("shown-{event}"), SETTLE));
    }
    let fresh = chrome.read(&read.origin);
    assert!(click(&mut chrome, &fresh, "Following").is_ok());
    assert!(sites.main.waits_for("shown-follow-pressed", SETTLE));

    let site = sites.main.shared.clone();
    *chrome.before_input.lock().unwrap() = Some(Box::new(move || {
        *site.told_option.lock().unwrap() = true;
        site.changed.notify_all();
        let deadline = Instant::now() + SETTLE;
        while !site
            .seen
            .lock()
            .unwrap()
            .iter()
            .any(|request| request == "shown-option-label-changed")
        {
            assert!(
                Instant::now() < deadline,
                "option label did not change before the choice"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }));
    let selection = click(&mut chrome, &fresh, "Size 42");
    assert!(
        matches!(selection, Err(ClickDriveError::TargetChanged { focused: false, ref remedy })
        if remedy.contains("Size 43")),
        "{selection:?}"
    );
    for event in [
        "indexed-deleted",
        "virtual-deleted",
        "option-input",
        "option-change",
    ] {
        assert!(
            !sites.main.seen(&format!("shown-{event}")),
            "unexpected {event}"
        );
    }
}

struct Sites {
    main: Site,
    embedded: Site,
    embedded_host: &'static str,
}

/// The embedded page once in a process of its own and once in the page's.
fn each_embedding(check: impl Fn(&mut Chrome, &Sites)) {
    for embedded_host in ["localhost", "127.0.0.1"] {
        println!("the embedded page is on {embedded_host}");
        let sites = Sites {
            main: Site::open(),
            embedded: Site::open(),
            embedded_host,
        };
        check(&mut Chrome::start(), &sites);
    }
}

const SETTLE: Duration = Duration::from_millis(500);

fn nothing_reached_the_embedded_page(sites: &Sites) {
    std::thread::sleep(SETTLE);
    let requests = sites.embedded.requests();
    assert!(
        !requests
            .iter()
            .any(|seen| seen.starts_with("embedded-text") || seen.starts_with("embedded-key")),
        "{requests:?}"
    );
}

#[test]
#[ignore = "ci: requires the hosted Ubuntu Chrome Stable package"]
fn linux_browser_real_page_cannot_send_input_to_an_embedded_page() {
    for page in [LYING, NAMED] {
        input_stays_out_of_the_embedded_page(page);
    }
}

fn input_stays_out_of_the_embedded_page(page: &str) {
    each_embedding(|chrome, sites| {
        let read = chrome.open_and_use(sites, page);
        for clear_first in [false, true] {
            let typed = chrome.type_text(&read, "Field", "hello", clear_first);
            nothing_reached_the_embedded_page(sites);
            assert_eq!(
                typed.to_value()["detail"]["reason_code"],
                if clear_first {
                    "type_clear_not_ready"
                } else {
                    "type_focus_not_ready"
                }
            );
        }
        let pressed = chrome.press(&read, "Field", Key::Enter);
        nothing_reached_the_embedded_page(sites);
        super::assert_focus_lost(&pressed);
        assert!(
            sites.main.seen("moved"),
            "the page never moved the focus, so this proves nothing"
        );
    });
}

#[test]
#[ignore = "ci: requires the hosted Ubuntu Chrome Stable package"]
fn linux_browser_real_input_that_missed_the_page_is_noticed() {
    each_embedding(|chrome, sites| {
        let read = chrome.open_and_use(sites, LATE);
        chrome.move_focus_before_input(sites);
        let typed = chrome.type_text(&read, "Field", "hello", false);
        // This is what Chrome does, and why the question afterwards is needed.
        assert!(
            sites.embedded.waits_for("embedded-text?hello", SETTLE),
            "{typed:?} {:?} {:?}",
            sites.main.requests(),
            sites.embedded.requests()
        );
        assert!(!sites.main.seen("text?hello"));
        assert_eq!(
            typed,
            BrowserTypeResult::NotReady {
                reason_code: "type_focus_not_ready".into(),
                command_sent: Some(true),
            }
        );

        let read = chrome.open_and_use(sites, LATE);
        chrome.move_focus_before_input(sites);
        let pressed = chrome.press(&read, "Field", Key::Enter);
        assert!(
            sites.embedded.waits_for("embedded-key?Enter", SETTLE),
            "{:?}",
            sites.embedded.requests()
        );
        assert!(!sites.main.seen("key?Enter"));
        super::assert_focus_lost(&pressed);
    });
}

#[test]
#[ignore = "ci: requires the hosted Ubuntu Chrome Stable package"]
fn linux_browser_real_press_guard_stops_a_row_inserted_after_the_last_look() {
    let sites = Sites {
        main: Site::open(),
        embedded: Site::open(),
        embedded_host: "localhost",
    };
    let mut chrome = Chrome::start();
    let read = chrome.open(&sites, MOVING_ROW);
    let open = read.field("Open");
    let target = open.backend_identity.as_ref().unwrap();
    let expected = (open.classification.as_deref().ok(), open.shown.as_ref());
    chrome.move_focus_before_input(&sites);
    let first = chrome.driver.click_classified(
        CONTEXT,
        target,
        1,
        &read.origin,
        expected,
        DEADLINE_MS,
        &mut |_| {},
    );
    assert_eq!(
        first,
        Err(ClickDriveError::Navigation(
            NavigationDriveError::TargetMoved
        ))
    );
    assert!(sites.main.seen("moved"));
    assert!(!sites.main.seen("opened"));

    let second = chrome.driver.click_classified(
        CONTEXT,
        target,
        1,
        &read.origin,
        expected,
        DEADLINE_MS,
        &mut |_| {},
    );
    assert!(second.is_ok(), "{second:?}");
    assert!(
        sites.main.waits_for("opened", SETTLE),
        "{:?}",
        sites.main.requests()
    );
    assert!(!sites
        .main
        .requests()
        .iter()
        .any(|request| request.starts_with("wrong-")));
}

#[test]
#[ignore = "ci: requires the hosted Ubuntu Chrome Stable package"]
fn linux_browser_real_press_guard_lets_ordinary_controls_be_pressed() {
    let sites = Sites {
        main: Site::open(),
        embedded: Site::open(),
        embedded_host: "localhost",
    };
    let mut chrome = Chrome::start();
    chrome.open(&sites, ORDINARY_CONTROLS);
    for label in ["Card", "Covered", "Component", "Tile", "Agree"] {
        let read = chrome.read(&sites.main.at("127.0.0.1"));
        let control = read.field(label);
        let clicked = chrome.driver.click_classified(
            CONTEXT,
            control.backend_identity.as_ref().unwrap(),
            1,
            &read.origin,
            (
                control.classification.as_deref().ok(),
                control.shown.as_ref(),
            ),
            DEADLINE_MS,
            &mut |_| {},
        );
        assert!(clicked.is_ok(), "{label}: {clicked:?}");
        assert!(
            sites.main.waits_for(&format!("pressed-{label}"), SETTLE),
            "{label}: {:?}",
            sites.main.requests()
        );
    }
    assert!(!sites.main.seen("wrong-look"));

    // By a picture's point: the free part of the card, which only the link's
    // `::after` covers, and the text and the padding of the component.
    let origin = sites.main.at("127.0.0.1");
    let inside = chrome
        .read(&origin)
        .field("Component")
        .classification
        .clone()
        .unwrap();
    for (x_css, y_css, name) in [
        (200.0, 58.0, Some("Card")),
        (116.0, 159.0, Some("Component")),
        (230.0, 159.0, None),
    ] {
        let position = BrowserClickPosition { x_css, y_css };
        let presses = || {
            let name = format!("pressed-{}", name.unwrap_or_default());
            let requests = sites.main.requests();
            requests.iter().filter(|seen| **seen == name).count()
        };
        let before = presses();
        let point = chrome
            .driver
            .classify_point(CONTEXT, position, 1, &origin, DEADLINE_MS)
            .unwrap()
            .unwrap();
        assert_eq!(
            point.activation_target_identity == inside.activation_target_identity,
            name == Some("Component"),
            "{x_css}: {point:?}"
        );
        let clicked = chrome.driver.click_point_classified(
            CONTEXT,
            position,
            1,
            &origin,
            &point,
            DEADLINE_MS,
            &mut |_| {},
        );
        assert!(clicked.is_ok(), "{x_css}: {clicked:?}");
        let end = Instant::now() + SETTLE;
        while name.is_some() && presses() == before && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(5));
        }
        let more = usize::from(name.is_some());
        assert_eq!(presses(), before + more, "{:?}", sites.main.requests());
    }
}

#[test]
#[ignore = "ci: requires the hosted Ubuntu Chrome Stable package"]
fn linux_browser_real_ordinary_fields_take_text_and_keys() {
    each_embedding(|chrome, sites| {
        chrome.open(sites, ORDINARY);
        for (label, text, clear_first, expected) in [
            ("Text", " new", false, Some("Text=old new")),
            ("Text", "newer", true, Some("Text=newer")),
            ("Area", "\nnew", false, Some("Area=old\nnew")),
            ("Editor", " new", false, Some("Editor=old new")),
            ("Editor", "newer", true, Some("Editor=newer")),
            ("Own editor", "text", false, Some("Own editor=text")),
            ("Number", "12", false, Some("Number=12")),
            ("Number", "letters", true, None),
            ("Email", "a@example.com", false, Some("Email=a@example.com")),
            ("Full", "d", false, None),
            ("Refusing", "x", false, None),
            ("Text", "", false, None),
            ("Text", "\n", false, None),
            ("Next", "1", false, Some("Next=1")),
            ("Into frame", "1", false, Some("Into frame=1")),
        ] {
            let read = chrome.read(&sites.main.at("127.0.0.1"));
            let typed = chrome.type_text(&read, label, text, clear_first);
            assert_eq!(typed, BrowserTypeResult::Ok, "{label} {text:?}");
            if let Some(expected) = expected {
                let expected = format!(
                    "text?{}",
                    expected
                        .replace(' ', "%20")
                        .replace('\n', "%0A")
                        .replace('=', "%3D")
                        .replace('@', "%40")
                );
                assert!(
                    sites.main.waits_for(&expected, Duration::from_secs(2)),
                    "{label} {text:?}: {:?}",
                    sites.main.requests()
                );
            }
        }
        // Tab from the last field goes into the embedded page.
        for (label, key) in [
            ("Text", Key::End),
            ("Text", Key::Tab),
            ("Into frame", Key::Tab),
            ("Editor", Key::Enter),
        ] {
            let read = chrome.read(&sites.main.at("127.0.0.1"));
            let pressed = chrome.press(&read, label, key);
            assert!(
                matches!(pressed, Ok(BrowserClickOutcome::KeyPressed { .. })),
                "{label} {key:?}: {pressed:?}"
            );
        }
        // A field inside the embedded page, which the Fonso may use as well.
        let read = chrome.read(&sites.main.at("127.0.0.1"));
        assert_eq!(
            chrome.type_text(&read, "Embedded field", "inside", true),
            BrowserTypeResult::Ok
        );
        assert!(sites
            .embedded
            .waits_for("embedded-text?inside", Duration::from_secs(2)));
        let read = chrome.read(&sites.main.at("127.0.0.1"));
        let pressed = chrome.press(&read, "Embedded field", Key::Enter);
        assert!(
            matches!(pressed, Ok(BrowserClickOutcome::KeyPressed { .. })),
            "{pressed:?}"
        );
        assert!(sites
            .embedded
            .waits_for("embedded-key?Enter", Duration::from_secs(2)));
    });
}
