//! Signing in to a page that is embedded in another site's page. It can keep its
//! token without a cookie, so its address is all that shows it was there.

use super::*;
use std::io::{Cursor, Read};

const SHOP: &str = "https://shop.example.com/checkout";
const PAY: &str = "https://login.pay.example.net/embed";
const PROFILE: &str = "default";

/// Chrome with the Fonso's own tab, `main`, and what else the test adds.
struct Chrome {
    targets: Vec<Value>,
    main_tree: Option<String>,
    replies: VecDeque<Cursor<Vec<u8>>>,
    /// How often Chrome still refuses to read a tab, and why.
    refuses: usize,
    refusal: &'static str,
}

fn target(id: &str, kind: &str, url: &str) -> Value {
    json!({"targetId":id,"type":kind,"url":url,"browserContextId":PROFILE})
}

fn frame(url: &str) -> Value {
    json!({"frame":{"id":url,"loaderId":"loader","url":url}})
}

impl Chrome {
    /// Encode the simulated browser's frame tree before the timed read. On a
    /// busy runner, building a 24 MB reply can itself take the entire deadline.
    /// The driver still reads and decodes every byte under its usual deadline.
    fn set_frames(&mut self, frames: Vec<Value>) {
        let mut tree = frame(SHOP);
        tree["childFrames"] = Value::Array(frames);
        self.main_tree = Some(tree.to_string());
    }

    fn send(&mut self, message: Value) {
        let mut message = serde_json::to_vec(&message).unwrap();
        message.push(0);
        self.replies.push_back(Cursor::new(message));
    }
}

impl CdpPipeIo for Chrome {
    fn write_frame(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        let command: Value = serde_json::from_slice(bytes.strip_suffix(b"\0").unwrap()).unwrap();
        let session = command["sessionId"].as_str().unwrap_or_default();
        let tab = self
            .targets
            .iter()
            .find(|target| target["targetId"] == session.trim_start_matches("session-"));
        let method = command["method"].as_str().unwrap();
        if method == "Page.getNavigationHistory" && self.refuses > 0 {
            self.refuses -= 1;
            self.send(json!({
                "id":command["id"],
                "sessionId":command["sessionId"],
                "error":{"code":-32000,"message":self.refusal}
            }));
            return Ok(());
        }
        let result = match method {
            "Target.getTargetInfo" => json!({"targetInfo":self.targets[0]}),
            "Target.getTargets" => json!({"targetInfos":self.targets}),
            "Target.attachToTarget" => {
                let id = command["params"]["targetId"].as_str().unwrap();
                json!({"sessionId":format!("session-{id}")})
            }
            "Page.getNavigationHistory" => {
                json!({"currentIndex":0,"entries":[{"id":1,"url":tab.unwrap()["url"]}]})
            }
            "Page.getFrameTree" => {
                if let Some(tree) = self
                    .main_tree
                    .as_ref()
                    .filter(|_| session == "session-main")
                {
                    let reply = format!(
                        "{{\"id\":{},\"sessionId\":{},\"result\":{{\"frameTree\":{tree}}}}}\0",
                        command["id"], command["sessionId"]
                    );
                    self.replies.push_back(Cursor::new(reply.into_bytes()));
                    return Ok(());
                }
                json!({"frameTree":frame(tab.unwrap()["url"].as_str().unwrap())})
            }
            "Storage.getCookies" => json!({"cookies":[]}),
            _ => json!({}),
        };
        self.send(json!({"id":command["id"],"sessionId":command["sessionId"],"result":result}));
        Ok(())
    }

    fn read(&mut self, destination: &mut [u8]) -> std::io::Result<PipeRead> {
        let Some(reply) = self.replies.front_mut() else {
            return Ok(PipeRead::WouldBlock);
        };
        // A large frame tree spans hundreds of reads. Copy only the requested
        // bytes, not the whole remaining reply on each read.
        let count = reply.read(destination)?;
        if reply.position() == reply.get_ref().len() as u64 {
            self.replies.pop_front();
        }
        Ok(PipeRead::Bytes(count))
    }

    fn wait_readable(&mut self, _: Duration) -> std::io::Result<()> {
        Ok(())
    }
}

fn soon() -> Instant {
    Instant::now() + crate::test_support::HANG_GUARD
}

/// The Fonso's browser, which shows the shop.
fn with_the_fonso() -> CdpNavigationDriver<Chrome> {
    let chrome = Chrome {
        targets: vec![target("main", "page", SHOP)],
        main_tree: None,
        replies: VecDeque::new(),
        refuses: 0,
        refusal: TAB_IS_CHANGING_PAGES,
    };
    let mut driver =
        CdpNavigationDriver::new(chrome, CdpTransport::new(), CdpFrameDecoder::default());
    driver.attachment = Some(AttachedTarget {
        target_id: "main".into(),
        session_id: "session-main".into(),
        context_key: "route".into(),
    });
    driver
}

fn handed_over() -> CdpNavigationDriver<Chrome> {
    let mut driver = with_the_fonso();
    driver.begin_handoff_evidence("route", soon()).unwrap();
    driver
}

/// Whether the Fonso has to ask before it types into each of these pages after
/// the person gave the window back.
fn asks_after_handback<const N: usize>(
    mut driver: CdpNavigationDriver<Chrome>,
    pages: [&str; N],
) -> [bool; N] {
    let signed_in = SignedInDomains::default();
    signed_in
        .initialize_profile("agent", PROFILE, "uuid", true)
        .unwrap();
    let mark = signed_in
        .record_handoff("agent", PROFILE, "https://shop.example.com")
        .unwrap()
        .unwrap();
    let domains = driver.finish_handoff_evidence(soon()).ok();
    signed_in.finish_handoff(mark, domains);
    pages.map(|page| {
        let origin = handoff_origin(page).unwrap().unwrap();
        signed_in.is_signed_in("agent", PROFILE, &origin)
    })
}

const ELSEWHERE: &str = "https://elsewhere.example.org/";

#[test]
fn an_embedded_page_with_a_token_but_no_cookie_still_asks_after_the_handback() {
    let mut driver = handed_over();
    driver.pipe.targets.push(target("embedded", "iframe", PAY));
    assert_eq!(
        asks_after_handback(driver, [PAY, SHOP, ELSEWHERE]),
        [true, true, false]
    );
}

#[test]
fn an_embedded_page_in_the_tabs_own_process_still_asks_after_the_handback() {
    let mut driver = handed_over();
    let mut around = frame("https://frame.example.info/");
    around["childFrames"] = json!([frame(PAY)]);
    driver.pipe.set_frames(vec![frame("about:blank"), around]);
    assert_eq!(
        asks_after_handback(driver, [PAY, "https://frame.example.info/", ELSEWHERE]),
        [true, true, false]
    );
}

#[test]
fn an_embedded_page_that_was_there_during_one_look_still_asks() {
    for own_process in [true, false] {
        let mut driver = handed_over();
        if own_process {
            let embedded = target("embedded", "iframe", PAY);
            driver.pipe.targets.push(embedded);
        } else {
            driver.pipe.set_frames(vec![frame(PAY)]);
        }
        driver.sample_handoff_evidence(soon()).unwrap();
        driver.pipe.targets.truncate(1);
        driver.pipe.main_tree = None;
        assert_eq!(
            asks_after_handback(driver, [PAY, ELSEWHERE]),
            [true, false],
            "own process: {own_process}"
        );
    }
}

#[test]
fn an_embedded_page_that_came_and_went_between_two_looks_still_asks() {
    let embedded = |url| json!({"targetInfo":target("embedded", "iframe", url)});
    for (method, params) in [
        ("Target.targetCreated", embedded(PAY)),
        ("Target.targetInfoChanged", embedded(PAY)),
        ("Target.attachedToTarget", embedded(PAY)),
        ("Page.frameNavigated", frame(PAY)),
    ] {
        let mut driver = handed_over();
        driver
            .pipe
            .send(json!({"method":method,"sessionId":"session-main","params":params}));
        assert_eq!(
            asks_after_handback(driver, [PAY, ELSEWHERE]),
            [true, false],
            "{method}"
        );
    }
}

#[test]
fn an_embedded_page_of_another_profile_says_nothing_about_this_one() {
    let mut driver = handed_over();
    let mut other = target("embedded", "iframe", PAY);
    other["browserContextId"] = json!("other");
    driver.pipe.targets.push(other);
    assert_eq!(asks_after_handback(driver, [PAY]), [false]);
}

#[test]
fn a_page_full_of_advertising_is_read_completely() {
    let mut driver = handed_over();
    let mut frames = Vec::new();
    let long = "x".repeat(200 * 1024);
    for ad in 0..60 {
        let url = format!("https://ad-{ad}.example/?{long}");
        driver
            .pipe
            .targets
            .push(target(&format!("ad-{ad}"), "iframe", &url));
        frames.push(frame(&format!("https://in-page-{ad}.example/?{long}")));
    }
    for nameless in [
        "",
        "about:blank",
        "about:srcdoc",
        "chrome-error://chromewebdata/",
        &format!("data:text/html,{long}"),
    ] {
        frames.push(frame(nameless));
    }
    driver.pipe.set_frames(frames);
    let pages: [String; 121] = std::array::from_fn(|i| match i {
        0..60 => format!("https://ad-{i}.example/"),
        60..120 => format!("https://in-page-{}.example/", i - 60),
        _ => ELSEWHERE.to_owned(),
    });
    let asks = asks_after_handback(driver, pages.each_ref().map(String::as_str));
    for (page, asked) in pages.iter().zip(asks) {
        assert_eq!(asked, page != ELSEWHERE, "{page}");
    }
}

#[test]
fn more_embedded_pages_than_can_be_read_make_every_site_ask() {
    for own_process in [true, false] {
        let mut driver = handed_over();
        if own_process {
            driver
                .pipe
                .targets
                .extend(vec![target("embedded", "iframe", PAY); MAX_EMBEDDED + 1]);
        } else {
            driver.pipe.set_frames(vec![frame(PAY); MAX_EMBEDDED + 1]);
        }
        assert_eq!(asks_after_handback(driver, [ELSEWHERE]), [true]);
    }
}

#[test]
fn a_tab_that_does_not_answer_during_the_handoff_is_asked_again_at_the_end() {
    let late = || {
        Err(NavigationDriveError::CommandDeadline {
            method: "Page.getFrameTree".into(),
            command_sent: true,
        })
    };
    let mut evidence = Evidence::default();
    for _ in 0..MAX_UNANSWERED {
        assert!(evidence.asks_for_frames(HistoryRead::Sample));
        evidence.note_frames(late(), HistoryRead::Sample).unwrap();
    }
    assert!(!evidence.asks_for_frames(HistoryRead::Sample));
    assert!(evidence.asks_for_frames(HistoryRead::Ending));
    for read in [HistoryRead::Opening, HistoryRead::Ending] {
        assert!(evidence.note_frames(late(), read).is_err());
    }
    assert!(evidence
        .note_frames(Err(NavigationDriveError::CdpFailure), HistoryRead::Sample)
        .is_err());
}

#[test]
fn a_tab_that_is_changing_pages_is_read_again_until_it_answers() {
    let mut driver = with_the_fonso();
    driver.pipe.refuses = 3;
    driver.begin_handoff_evidence("route", soon()).unwrap();
    driver.pipe.refuses = 3;
    driver.sample_handoff_evidence(soon()).unwrap();
    driver.pipe.refuses = 3;
    assert_eq!(
        asks_after_handback(driver, [SHOP, ELSEWHERE]),
        [true, false]
    );
}

#[test]
fn a_tab_that_is_gone_is_not_read_again() {
    let mut driver = handed_over();
    driver.pipe.refuses = 3;
    driver.pipe.refusal = "Session with given id not found.";
    assert!(driver.sample_handoff_evidence(soon()).is_err());
    assert_eq!(driver.pipe.refuses, 2);
    assert_eq!(asks_after_handback(driver, [ELSEWHERE]), [true]);
}
