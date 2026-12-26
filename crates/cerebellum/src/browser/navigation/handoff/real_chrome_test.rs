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
                let mut connection = connection.unwrap();
                connection
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                if connection
                    .read(&mut [0_u8; 2048])
                    .is_ok_and(|count| count > 0)
                {
                    let _ = connection.write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/html\r\nContent-Length: 15\r\n\r\n<!doctype html>");
                }
            }
        });
        Self {
            address,
            stop,
            thread: Some(thread),
        }
    }

    fn url(&self, domain: &str) -> String {
        format!("http://{domain}:{}", self.address.port())
    }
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
    let url = format!("{url}/");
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

#[test]
#[ignore = "ci: the hosted browser job supplies headless Chrome in CK_HANDOFF_TEST_CHROME"]
fn real_chrome_handoff_reads_back_history_closed_tabs_and_cookie_changes() {
    let executable = std::env::var_os("CK_HANDOFF_TEST_CHROME").expect("headless Chrome binary");
    let scratch = cortexkit_test_support::ScratchDir::new("handoff-chrome-profile");
    let profile = scratch.join("profile");
    let site = Site::start();
    let (commands, writer) = UnixStream::pair().unwrap();
    let (reader, responses) = UnixStream::pair().unwrap();
    let _chrome = crate::test_browser::spawn_barred(
        std::path::Path::new(&executable),
        &[
            "--headless=new".into(),
            "--remote-debugging-pipe".into(),
            "--no-startup-window".into(),
            "--no-first-run".into(),
            "--disable-background-networking".into(),
            "--no-proxy-server".into(),
            "--no-sandbox".into(),
            "--host-resolver-rules=MAP *.test 127.0.0.1, MAP * ~NOTFOUND".into(),
            format!("--user-data-dir={}", profile.display()).into(),
        ],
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
        Instant::now() + Duration::from_secs(8),
        SystemNavigationClock,
    );
    driver.ensure_attached("route", cap.0, &mut cap.1).unwrap();
    let main = driver.attachment.as_ref().unwrap().session_id.clone();
    navigate_tab(&mut driver, &main, &site.url("not-reopened.test"));
    navigate_tab(&mut driver, &main, &site.url("back.test"));
    navigate_tab(&mut driver, &main, &site.url("shown.test"));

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
        .find(|entry| entry["url"] == format!("{}/", site.url("back.test")))
        .unwrap();
    driver
        .handoff_read(
            "Page.navigateToHistoryEntry",
            Some(json!({"entryId":back["id"]})),
            Some(main.clone()),
            &mut cap,
        )
        .unwrap();
    loop {
        let history = driver
            .handoff_read(
                "Page.getNavigationHistory",
                None,
                Some(main.clone()),
                &mut cap,
            )
            .unwrap();
        let current = history["currentIndex"].as_u64().unwrap() as usize;
        if history["entries"][current]["id"] == back["id"] {
            break;
        }
    }
    navigate_tab(&mut driver, &main, &site.url("new-history.test"));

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
    navigate_tab(
        &mut driver,
        attach["sessionId"].as_str().unwrap(),
        &site.url("closed.test"),
    );
    driver
        .handoff_read(
            "Target.closeTarget",
            Some(json!({"targetId":tab})),
            None,
            &mut cap,
        )
        .unwrap();
    loop {
        let targets = driver
            .handoff_read("Target.getTargets", None, None, &mut cap)
            .unwrap();
        if !targets["targetInfos"]
            .as_array()
            .unwrap()
            .iter()
            .any(|info| info["targetId"] == tab)
        {
            break;
        }
    }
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
                "new-history.test",
                "closed.test",
                "changed.test",
                "added.test",
                "removed.test"
            ]
            .map(str::to_owned)
        )
    );
}
