//! A capture with an installed Chrome and a sign-in page that never answers.
//!
//! When a page load runs out of time, the capture asks the browser one small
//! question to tell a slow page from a hung browser. That works only if
//! Chrome answers the question while the load is still pending, which no
//! scripted browser can show.

use std::io::Read;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::AtomicBool;
use std::sync::Mutex;
use std::thread::JoinHandle;

use super::*;
use crate::browser_launch::BrowserProcessLiveness;
use cerebellum_core::identity::AcceptedBindFacts;

/// How long the capture lets the page load. Chrome opens its first tab within
/// this too, which can take over 8 seconds on a busy Windows runner.
pub(crate) const LOAD_DEADLINE_MS: u64 = 20_000;

/// A page on the loopback address whose server reads each request and never
/// answers it.
struct SilentPage {
    address: SocketAddr,
    request_lines: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    server: Option<JoinHandle<()>>,
}

impl SilentPage {
    fn open() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let request_lines = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let (seen, stopped) = (Arc::clone(&request_lines), Arc::clone(&stop));
        let server = std::thread::spawn(move || {
            // Kept open, because a closed connection would be an answer.
            let mut connections = Vec::new();
            for connection in listener.incoming() {
                if stopped.load(Ordering::Acquire) {
                    return;
                }
                let mut connection = connection.unwrap();
                connection
                    .set_read_timeout(Some(Duration::from_secs(1)))
                    .unwrap();
                // Chrome may also open a spare connection and send nothing.
                let mut request = [0_u8; 1024];
                let length = connection.read(&mut request).unwrap_or(0);
                let request = String::from_utf8_lossy(&request[..length]);
                if let Some(line) = request.lines().next() {
                    seen.lock().unwrap().push(line.to_owned());
                }
                connections.push(connection);
            }
        });
        Self {
            address,
            request_lines,
            stop,
            server: Some(server),
        }
    }

    fn url(&self) -> String {
        format!("http://{}/login", self.address)
    }
}

impl Drop for SilentPage {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let _ = TcpStream::connect(self.address);
        if let Some(server) = self.server.take() {
            let _ = server.join();
        }
    }
}

/// Launches the real browser and sends its sign-in page to `page_url`. A
/// capture takes only https addresses without a port, and port 443 isn't ours
/// to bind.
struct LocalPageLauncher {
    real: Arc<dyn CaptureLauncher>,
    page_url: String,
}

impl LocalPageLauncher {
    fn wrap(&self, real: Box<dyn CaptureBrowser>) -> Box<dyn CaptureBrowser> {
        Box::new(LocalPageBrowser {
            real,
            page_url: self.page_url.clone(),
        })
    }
}

impl CaptureLauncher for LocalPageLauncher {
    #[cfg(all(windows, windows_agent_browser_reviewed))]
    fn preflight_capture(&self) -> Result<(), Value> {
        self.real.preflight_capture()
    }

    fn launch_capture(
        &self,
        accepted: &AcceptedBindFacts,
        launch_attempt_id: &str,
        placement: &CapturePlacement,
    ) -> Result<Box<dyn CaptureBrowser>, CaptureLaunchRefusal> {
        self.real
            .launch_capture(accepted, launch_attempt_id, placement)
            .map(|browser| self.wrap(browser))
    }

    fn launch_capture_cancellable(
        &self,
        accepted: &AcceptedBindFacts,
        launch_attempt_id: &str,
        placement: &CapturePlacement,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Box<dyn CaptureBrowser>, (CaptureLaunchRefusal, CaptureScratch)> {
        self.real
            .launch_capture_cancellable(accepted, launch_attempt_id, placement, cancelled)
            .map(|browser| self.wrap(browser))
    }

    fn scratch_on_unproven_cleanup(&self) -> CaptureScratch {
        self.real.scratch_on_unproven_cleanup()
    }
}

struct LocalPageBrowser {
    real: Box<dyn CaptureBrowser>,
    page_url: String,
}

impl CaptureBrowser for LocalPageBrowser {
    fn navigate(&mut self, _url: &str, deadline_ms: u64) -> Result<(), CaptureNavigateError> {
        self.real.navigate(&self.page_url, deadline_ms)
    }

    fn present(&mut self, _deadline_ms: u64) -> Result<SignInWindow, CaptureDriveError> {
        panic!("a page that never answered must not be shown to the person")
    }

    fn main_frame_url(&mut self, deadline_ms: u64) -> Result<String, CaptureDriveError> {
        self.real.main_frame_url(deadline_ms)
    }

    fn has_credential_field(&mut self, deadline_ms: u64) -> Result<bool, CaptureDriveError> {
        self.real.has_credential_field(deadline_ms)
    }

    fn cookie_names_for_origin(
        &mut self,
        origin: &str,
        deadline_ms: u64,
    ) -> Result<BTreeSet<String>, CaptureDriveError> {
        self.real.cookie_names_for_origin(origin, deadline_ms)
    }

    fn has_open_tab(&mut self, deadline_ms: u64) -> Result<bool, CaptureDriveError> {
        self.real.has_open_tab(deadline_ms)
    }

    fn cookie_request_header(
        &mut self,
        url: &str,
        deadline_ms: u64,
    ) -> Result<Result<CookieHeader, CookieHeaderError>, CaptureDriveError> {
        self.real.cookie_request_header(url, deadline_ms)
    }

    fn verify_session(
        &mut self,
        url: &str,
        deadline_ms: u64,
    ) -> Result<SessionProbe, CaptureDriveError> {
        self.real.verify_session(url, deadline_ms)
    }

    fn liveness(&mut self) -> BrowserProcessLiveness {
        self.real.liveness()
    }

    fn close(&mut self) -> Result<(), CaptureDriveError> {
        self.real.close()
    }
}

/// Run a capture on `module`, whose launcher starts an installed browser and
/// whose drive deadline is [`LOAD_DEADLINE_MS`].
pub(crate) async fn a_page_that_never_answers_is_slow_and_not_a_hung_browser(
    module: &CaptureModule,
    accepted: &AcceptedBindFacts,
) {
    let page = SilentPage::open();
    let real = cerebellum_browser::for_tests::capture_fixture::launcher(module)
        .expect("the module starts real browsers");
    module.set_launcher(Arc::new(LocalPageLauncher {
        real,
        page_url: page.url(),
    }));
    let request = CaptureRequest {
        credential_domain: "127.0.0.1".into(),
        account: "synthetic".into(),
        fetch_url: "https://127.0.0.1/fetch".into(),
        login_url: "https://127.0.0.1/login".into(),
    };
    // A busy machine can need the whole time only to open Chrome's first tab. Such a
    // try says nothing about a page that doesn't answer, so it doesn't count.
    let (mut outcome, mut request_lines) = (None, Vec::new());
    let mut tries = Vec::new();
    for _ in 0..3 {
        let tried = run_approved(module, accepted, &request, || false).await;
        // A later try may only say that this one left its profile behind.
        tries.push(tried.reply.to_string());
        outcome = Some(tried);
        request_lines = page.request_lines.lock().unwrap().clone();
        if !request_lines.is_empty() {
            break;
        }
    }
    let outcome = outcome.unwrap();
    assert_eq!(
        outcome.reply,
        json!({
            "outcome": "capture_launch_failed",
            "stage": "navigate",
            "message": "The sign-in page on 127.0.0.1 didn't load: it didn't answer in time.",
            "remedy": "Try again later, because each try asks the person and the site or the network may be slow now. If it fails again, check login_url and tell the person.",
        }),
        "the server saw {request_lines:?}; the tries ended with {tries:#?}"
    );
    // The browser asked for the page, so the time ran out while the load was
    // pending and not before it began.
    assert!(
        request_lines
            .iter()
            .any(|line| line.starts_with("GET /login ")),
        "{request_lines:?}"
    );
}

#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "ci: requires the hosted Ubuntu Chrome Stable package and private Xvfb display"]
async fn linux_browser_real_capture_tells_a_silent_page_from_a_hung_browser() {
    use crate::browser_choice::{
        BrowserChoice, BrowserProduct, BrowserSettings, ConstructionHooks, PlaneInputs,
    };
    use crate::{HealthState, JournalPersistence, Planes};
    use cerebellum_browser::for_tests::capture_fixture::{
        capture_env_with_real_profile, PrivateTree, SharedFakeVault,
    };
    use cerebellum_browser::for_tests::resolution::{ResolutionWorkers, TEST_LOCK};
    use cerebellum_browser::for_tests::set_hooks;

    let _serial = TEST_LOCK.lock().await;
    assert_eq!(std::env::var("GITHUB_ACTIONS").as_deref(), Ok("true"));
    assert_eq!(
        std::env::var("RUNNER_ENVIRONMENT").as_deref(),
        Ok("github-hosted"),
        "run only on a provisioned, disposable runner"
    );
    let tree = PrivateTree::create();
    let fakes = fixture();
    // A capture is refused on Linux because no backup exclusion can be proven
    // there. The browser and the profile are real; only that proof is faked.
    let env = capture_env_with_real_profile(&fakes, LOAD_DEADLINE_MS, &tree.root);
    let mut input = PlaneInputs::new(
        BrowserSettings {
            choice: BrowserChoice::Automatic {
                product: BrowserProduct::ChromeStable,
            },
            ..BrowserSettings::default()
        },
        true,
    );
    set_hooks(
        &mut input,
        ConstructionHooks {
            capture_env: Some(env),
            ..ConstructionHooks::default()
        },
    );
    let planes = Planes::with_browser_state_impl(
        Arc::new(HealthState::new()),
        JournalPersistence::Isolated,
        None,
        None,
        input,
    );
    planes
        .capture
        .set_vault(Arc::new(SharedFakeVault(fakes.vault.clone())));
    a_page_that_never_answers_is_slow_and_not_a_hung_browser(&planes.capture, &accepted()).await;
    assert!(tree.entries().is_empty(), "{:?}", tree.entries());
    ResolutionWorkers::shared().wait_until_idle().await;
}
