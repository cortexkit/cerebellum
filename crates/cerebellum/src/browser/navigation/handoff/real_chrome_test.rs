use super::*;
use crate::browser_launch_readiness::UnixCdpPipe;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

struct Site {
    address: std::net::SocketAddr,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Site {
    fn start() -> Self {
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = server.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let thread = std::thread::spawn(move || {
            for connection in server.incoming() {
                if stopped.load(Ordering::Acquire) {
                    break;
                }
                let connection = connection.unwrap();
                // Chrome opens connections ahead of need. One that stays silent
                // must not hold up the others.
                std::thread::spawn(move || answer(connection));
            }
        });
        Self {
            address,
            stop,
            thread: Some(thread),
        }
    }

    fn url(&self, domain: &str) -> String {
        format!("http://{domain}:{}/", self.address.port())
    }

    /// A page of `domain` that embeds one of `embedded`, which saves a token in
    /// its storage and sets no cookie. The title of the page around it becomes
    /// `saved`, or `gone` if that page then removes the other one.
    fn around(&self, domain: &str, embedded: &str, title: &str) -> String {
        format!("{}{title}?{}token", self.url(domain), self.url(embedded))
    }
}

fn answer(mut connection: TcpStream) {
    connection
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let mut request = [0_u8; 2048];
    let Ok(count @ 1..) = connection.read(&mut request) else {
        return;
    };
    let request = String::from_utf8_lossy(&request[..count]);
    let path = request.split(' ').nth(1).unwrap_or_default();
    let body = match path.split_once('?') {
        None if path == "/token" => "<script>localStorage.setItem('token', 'synthetic');\
            parent.postMessage(localStorage.getItem('token'), '*')</script>"
            .to_owned(),
        Some((title, embedded)) => format!(
            "<script>addEventListener('message', event => {{\
             if (event.data !== 'synthetic') return;\
             if ('{title}' === '/gone') document.getElementById('embedded').remove();\
             document.title = '{title}'.slice(1)}})</script>\
             <iframe></iframe><iframe srcdoc=''></iframe>\
             <iframe id=embedded src='{embedded}'></iframe>"
        ),
        None => String::new(),
    };
    let body = format!("<!doctype html>{body}");
    let _ = connection.write_all(
        format!(
            "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/html\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .as_bytes(),
    );
}

impl Drop for Site {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let _ = TcpStream::connect(self.address);
        self.thread.take().unwrap().join().unwrap();
    }
}

fn navigate_tab(driver: &mut CdpNavigationDriver<UnixCdpPipe>, session: &str, url: &str) {
    let mut cap = (
        Instant::now() + Duration::from_secs(8),
        SystemNavigationClock,
    );
    driver
        .handoff_read(
            "Page.navigate",
            Some(json!({"url":url})),
            Some(session.into()),
            &mut cap,
        )
        .unwrap();
    // A reply to Page.navigate can precede the commit. Wait for the history
    // itself to report the new entry before asking the fixture to close it.
    loop {
        let history = driver
            .handoff_read(
                "Page.getNavigationHistory",
                None,
                Some(session.into()),
                &mut cap,
            )
            .unwrap();
        if history["entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["url"] == url)
        {
            break;
        }
    }
}

fn targets(driver: &mut CdpNavigationDriver<UnixCdpPipe>) -> Vec<Value> {
    let mut cap = (
        Instant::now() + Duration::from_secs(8),
        SystemNavigationClock,
    );
    let mut reply = driver
        .handoff_read("Target.getTargets", None, None, &mut cap)
        .unwrap();
    serde_json::from_value(reply.remove("targetInfos").unwrap()).unwrap()
}

/// Show a page that embeds another, and wait until that one has saved its token.
fn embed(driver: &mut CdpNavigationDriver<UnixCdpPipe>, tab: &str, session: &str, url: &str) {
    navigate_tab(driver, session, url);
    let title = if url.contains("/gone?") {
        "gone"
    } else {
        "saved"
    };
    let limit = Instant::now() + Duration::from_secs(8);
    while !targets(driver)
        .iter()
        .any(|info| info["targetId"] == tab && info["title"] == title)
    {
        assert!(Instant::now() < limit, "{url} did not embed its page");
    }
}

/// An embedded page of another site has a process of its own, unless Chrome was
/// started without site isolation. Then it shares the tab's.
#[test]
#[ignore = "ci: the hosted browser job supplies headless Chrome in CK_HANDOFF_TEST_CHROME"]
fn real_chrome_handoff_reads_back_history_closed_tabs_and_cookie_changes() {
    for isolated in [true, false] {
        hand_over_and_back(isolated);
    }
}

fn hand_over_and_back(isolated: bool) {
    let executable = std::env::var_os("CK_HANDOFF_TEST_CHROME").expect("headless Chrome binary");
    let scratch = cortexkit_test_support::ScratchDir::new("handoff-chrome-profile");
    let profile = scratch.join("profile");
    let site = Site::start();
    let (commands, writer) = UnixStream::pair().unwrap();
    let (reader, responses) = UnixStream::pair().unwrap();
    let mut arguments = vec![
        "--headless=new".into(),
        "--remote-debugging-pipe".into(),
        "--no-startup-window".into(),
        "--no-first-run".into(),
        "--disable-background-networking".into(),
        "--no-proxy-server".into(),
        "--no-sandbox".into(),
        "--host-resolver-rules=MAP *.test 127.0.0.1, MAP * ~NOTFOUND".into(),
        format!("--user-data-dir={}", profile.display()).into(),
    ];
    if isolated {
        arguments.push("--site-per-process".into());
    } else {
        arguments.push("--disable-site-isolation-trials".into());
        arguments.push("--disable-features=IsolateOrigins,site-per-process".into());
    }
    let _chrome = crate::test_browser::spawn_barred(
        std::path::Path::new(&executable),
        &arguments,
        &[],
        commands.as_raw_fd(),
        responses.as_raw_fd(),
    )
    .unwrap()
    .release()
    .unwrap();
    drop(commands);
    drop(responses);
    let pipe = UnixCdpPipe::new(writer, reader).unwrap();
    let mut driver =
        CdpNavigationDriver::new(pipe, CdpTransport::new(), CdpFrameDecoder::default());
    let mut cap = (
        Instant::now() + Duration::from_secs(30),
        SystemNavigationClock,
    );
    driver.ensure_attached("route", cap.0, &mut cap.1).unwrap();
    let attachment = driver.attachment.clone().unwrap();
    let (main, main_tab) = (attachment.session_id, attachment.target_id);
    navigate_tab(&mut driver, &main, &site.url("not-reopened.test"));
    navigate_tab(&mut driver, &main, &site.url("back.test"));
    embed(
        &mut driver,
        &main_tab,
        &main,
        &site.around("shown.test", "embedded-before.test", "saved"),
    );

    let cookie = |domain: &str, value: &str| json!({"name":"fixture","value":value,"domain":domain,"path":"/"});
    let before = json!({"cookies":[cookie("changed.test","before"), cookie("removed.test","before"), cookie("unchanged.test","same")]});
    driver
        .handoff_read("Storage.setCookies", Some(before), None, &mut cap)
        .unwrap();
    driver
        .begin_handoff_evidence("route", Instant::now() + Duration::from_secs(8))
        .unwrap();

    let history = driver
        .handoff_read(
            "Page.getNavigationHistory",
            None,
            Some(main.clone()),
            &mut cap,
        )
        .unwrap();
    let back = history["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["url"] == site.url("back.test"))
        .unwrap();
    driver
        .handoff_read(
            "Page.navigateToHistoryEntry",
            Some(json!({"entryId":back["id"]})),
            Some(main.clone()),
            &mut cap,
        )
        .unwrap();
    // The history names the page as soon as it's asked for. Wait until it's there.
    loop {
        let tree = driver
            .handoff_read("Page.getFrameTree", None, Some(main.clone()), &mut cap)
            .unwrap();
        if tree["frameTree"]["frame"]["url"] == back["url"] {
            break;
        }
    }
    navigate_tab(&mut driver, &main, &site.url("new-history.test"));
    for (around, embedded, title) in [
        ("briefly.test", "embedded-briefly.test", "gone"),
        ("around.test", "embedded.test", "saved"),
    ] {
        let url = site.around(around, embedded, title);
        embed(&mut driver, &main_tab, &main, &url);
    }
    assert_eq!(
        targets(&mut driver)
            .iter()
            .any(|info| info["type"] == "iframe"
                && info["url"] == format!("{}token", site.url("embedded.test"))),
        isolated
    );

    let target = driver
        .handoff_read(
            "Target.createTarget",
            Some(json!({"url":"about:blank"})),
            None,
            &mut cap,
        )
        .unwrap();
    let tab = target["targetId"].as_str().unwrap();
    let attach = driver
        .handoff_read(
            "Target.attachToTarget",
            Some(json!({"targetId":tab,"flatten":true})),
            None,
            &mut cap,
        )
        .unwrap();
    let session = attach["sessionId"].as_str().unwrap();
    navigate_tab(&mut driver, session, &site.url("closed.test"));
    // This tab isn't the Fonso's own, so only a look can name what is embedded
    // here if it shares the tab's process.
    embed(
        &mut driver,
        tab,
        session,
        &site.around("beside.test", "embedded-beside.test", "saved"),
    );
    driver
        .sample_handoff_evidence(Instant::now() + Duration::from_secs(8))
        .unwrap();
    driver
        .handoff_read(
            "Target.closeTarget",
            Some(json!({"targetId":tab})),
            None,
            &mut cap,
        )
        .unwrap();
    while targets(&mut driver)
        .iter()
        .any(|info| info["targetId"] == tab)
    {}
    driver
        .handoff_read("Storage.clearCookies", None, None, &mut cap)
        .unwrap();
    let after = json!({"cookies":[cookie("changed.test","after"), cookie("added.test","after"), cookie("unchanged.test","same")]});
    driver
        .handoff_read("Storage.setCookies", Some(after), None, &mut cap)
        .unwrap();

    let domains = driver
        .finish_handoff_evidence(Instant::now() + Duration::from_secs(8))
        .unwrap();
    assert_eq!(
        domains,
        BTreeSet::from(
            [
                "back.test",
                "shown.test",
                "embedded-before.test",
                "new-history.test",
                "briefly.test",
                "embedded-briefly.test",
                "around.test",
                "embedded.test",
                "closed.test",
                "beside.test",
                "embedded-beside.test",
                "changed.test",
                "added.test",
                "removed.test"
            ]
            .map(str::to_owned)
        ),
        "isolated: {isolated}"
    );
}
