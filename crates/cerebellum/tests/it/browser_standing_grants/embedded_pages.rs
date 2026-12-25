//! A page of the person's own network inside a public page: what a permission covers,
//! what the card says, and what the Fonso hears.

use std::collections::VecDeque;

use super::*;
use cerebellum::browser::navigation::CdpNavigationDriver;
use cerebellum::browser_launch_readiness::{CdpPipeIo, PipeRead};
use cerebellum::cdp::{CdpFrameDecoder, CdpTransport};

const ROUTER: &str = "http://192.168.1.1";
const ADVERTISEMENT: &str = "https://ads.example.net";
const WHY: &str = "This page shows content from the person's own network, so it needs their approval for this site.";
const KEPT_CHANGING: &str = "The page kept changing while its picture was taken, so there is no picture. Wait a moment and take the screenshot again, or take a snapshot to read the page.";
const FACT: &str = "This page also shows content from your own network. If you allow it, the Fonso sees that, too.";

fn frame(id: &str, parent: Option<&str>, origin: &str, url: String) -> FrameDocument {
    FrameDocument {
        network: DocumentNetwork::default(),
        navigation_revision: 0,
        frame_id: id.into(),
        parent_id: parent.map(str::to_string),
        session_id: format!("session-{id}"),
        loader_id: format!("loader-{id}"),
        url,
        origin: origin.into(),
    }
}

/// A public page with these pages in it, given as origin and address.
fn embeds(fixture: &Fixture, pages: &[(&str, &str)]) {
    let mut frames = vec![frame("main", None, PUBLIC, format!("{PUBLIC}/"))];
    for (number, (origin, url)) in pages.iter().enumerate() {
        let id = format!("child-{number}");
        frames.push(frame(&id, Some("main"), origin, (*url).into()));
    }
    *fixture.browser.frames.lock().unwrap() = frames;
}

#[cfg(any(not(windows), windows_agent_browser_reviewed))] // On Windows only a build with the browser's release key can start one.
async fn opened(fixture: &mut Fixture, session: Session<'_>) -> Route {
    pause_at_millisecond(&fixture.planes);
    let route = fixture.route(session).await;
    let page = navigation(&format!("{PUBLIC}/"), 1);
    let navigated = fixture.call(&route, "browser.navigate", page).await;
    assert_authorized(&navigated, "the public page");
    route
}

/// The card that a request for the public page raises, and which the person declines.
async fn card_for(fixture: &Fixture, route: &Route) -> Value {
    let mut cards = Vec::new();
    let request = json!({"action":"open_grant","origins":[PUBLIC],"hazards":[]});
    let decline = json!({"decision": "deny"});
    let reply = fixture
        .call_answering(route, "browser_use", request, decline, |card| {
            cards.push(card.clone())
        })
        .await;
    assert_eq!(cards.len(), 1, "{reply}");
    cards.remove(0)
}

fn says_so(card: &Value) -> bool {
    let facts = card["params"]["facts"].as_array().unwrap();
    facts.iter().any(|fact| fact["value"] == FACT)
}

const WITHOUT_ALL_SITES: [&str; 3] = ["allow_30m", "allow_origin_always", "deny"];

/// A yes for all public sites names no page of the local network, so with it alone a
/// picture is refused and a text read leaves the page out, as without any permission.
#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))] // On Windows only a build with the browser's release key can start one.
async fn all_public_sites_never_covers_an_embedded_local_page() {
    for permission in [
        None,
        Some("allow_all_sites_30m"),
        Some("allow_all_sites_always"),
    ] {
        let mut fixture = Fixture::new();
        let session = Session::primary("c-router", AGENT).asking();
        let route = opened(&mut fixture, session).await;
        if let Some(choice) = permission {
            let request = json!({"action":"open_grant","origins":[PUBLIC],"hazards":[]});
            let yes = fixture.accepted_website_answer(choice);
            fixture
                .call_answering(&route, "browser_use", request, yes, |_| {})
                .await;
        }
        let rows = usize::from(permission.is_some());
        assert_eq!(permission_support::count(&fixture.planes), rows);
        embeds(&fixture, &[(ROUTER, "http://192.168.1.1/")]);

        let decline = json!({"decision": "deny"});
        let picture = fixture
            .call_answering(&route, "browser.screenshot", json!({}), decline, |_| {})
            .await;
        assert!(picture["image"].is_null(), "{permission:?}: {picture}");

        let read = json!({"mode": "actionable"});
        let snapshot = fixture.call(&route, "browser.snapshot", read).await;
        assert_authorized(&snapshot, "the public page");
        let text = snapshot["state_text"].as_str().unwrap();
        assert!(text.contains(WHY), "{permission:?}: {snapshot}");
        assert_eq!(fixture.browser.readable_frames.lock().unwrap().len(), 1);
    }
}

/// The site on the card is the public one, so only the card can tell the person that a
/// yes shows a page of their own network, too.
#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))] // On Windows only a build with the browser's release key can start one.
async fn the_card_says_that_the_page_shows_the_persons_own_network() {
    let mut fixture = Fixture::new();
    let session = Session::primary("c-router-card", AGENT).asking();
    let route = opened(&mut fixture, session).await;
    embeds(&fixture, &[(ROUTER, "http://192.168.1.1/")]);
    let mut cards = Vec::new();
    let decline = json!({"decision": "deny"});
    let picture = fixture
        .call_answering(&route, "browser.screenshot", json!({}), decline, |card| {
            cards.push(card.clone())
        })
        .await;
    assert_eq!(
        picture["detail"]["reason"], "embedded_local_page",
        "{picture}"
    );
    assert_eq!(cards.len(), 1);
    assert_eq!(
        cards[0]["params"]["facts"][0]["value"], FACT,
        "{}",
        cards[0]
    );
    assert_eq!(option_ids(&cards[0]), WITHOUT_ALL_SITES);
}

/// Where nobody can be asked during the call, the Fonso hears why it has to ask.
#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))] // On Windows only a build with the browser's release key can start one.
async fn a_refused_picture_says_why_it_needs_the_persons_approval() {
    let mut fixture = Fixture::new();
    let route = opened(&mut fixture, Session::primary("c-router-why", AGENT)).await;
    embeds(&fixture, &[(ROUTER, "http://192.168.1.1/")]);
    let identity = &route.identity;
    let caller = cerebellum::authorization::StandingCaller {
        holder: cerebellum::agent_grants::GrantHolder::Head {
            agent_id: AGENT.into(),
        },
    };
    let capability = cerebellum::browser::BrowserCapability::Screenshot;
    let refused = cerebellum::authorization::with_standing_caller(
        Some(caller),
        fixture
            .planes
            .browser
            .dispatch(identity, capability, &json!({})),
    )
    .await;
    assert_eq!(refused["outcome"], "authorization_denied", "{refused}");
    assert_eq!(refused["detail"]["reason"], "embedded_local_page");
    assert_eq!(
        refused["detail"]["grant_request"]["origins"],
        json!([PUBLIC])
    );
    let remedy = refused["remedy"].as_str().unwrap();
    assert!(remedy.starts_with(WHY), "{refused}");
    assert!(remedy.contains("open_grant"), "{refused}");
}

/// Advertisements often stand in a sandboxed frame without an origin. A text read leaves
/// them out, but they say nothing about the person's network.
#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))] // On Windows only a build with the browser's release key can start one.
async fn only_a_local_page_changes_the_next_card() {
    let advertisement = ("null", "https://ads.example.net/banner");
    let router = (ROUTER, "http://192.168.1.1/");
    let cases: [(&[(&str, &str)], bool); 4] = [
        (&[], false),
        (&[advertisement], false),
        (&[router], true),
        (&[advertisement, router], true),
    ];
    for (pages, local) in cases {
        let mut fixture = Fixture::new();
        let session = Session::primary("c-next-card", AGENT).asking();
        let route = opened(&mut fixture, session).await;
        embeds(&fixture, pages);
        let read = json!({"mode": "actionable"});
        let snapshot = fixture.call(&route, "browser.snapshot", read).await;
        let text = snapshot["state_text"].as_str().unwrap();
        assert_eq!(text.contains(WHY), local, "{pages:?}: {snapshot}");

        let card = card_for(&fixture, &route).await;
        assert_eq!(says_so(&card), local, "{pages:?}: {card}");
        if local {
            assert_eq!(option_ids(&card), WITHOUT_ALL_SITES, "{pages:?}");
        } else {
            assert_eq!(option_ids(&card), ALL_OPTIONS, "{pages:?}");
        }
    }
}

/// A page can take the local page out before the person is asked and put it back after
/// the yes, so a later look without it doesn't take the fact off the card.
#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))] // On Windows only a build with the browser's release key can start one.
async fn a_local_page_that_is_gone_again_stays_on_the_card() {
    for all_sites in [false, true] {
        let mut fixture = Fixture::new();
        if all_sites {
            fixture.seed(AGENT, GrantSubject::AllSites, 3, &[]);
        }
        let session = Session::primary("c-gone-again", AGENT).asking();
        let route = opened(&mut fixture, session).await;
        let read = json!({"mode": "actionable"});
        // With the router, then only with an advertisement, then with nothing at all.
        for pages in [
            &[(ROUTER, "http://192.168.1.1/")][..],
            &[("null", "https://ads.example.net/banner")],
            &[],
        ] {
            embeds(&fixture, pages);
            let snapshot = fixture.call(&route, "browser.snapshot", read.clone()).await;
            assert_authorized(&snapshot, "the public page");
        }
        let card = card_for(&fixture, &route).await;
        assert!(says_so(&card), "all sites: {all_sites}: {card}");
        assert_eq!(option_ids(&card), WITHOUT_ALL_SITES, "{all_sites}");
    }
}

/// A person who answers a card without the fact hasn't been told of the local page, so
/// that card must not be shared by a request that has to say it.
#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))] // On Windows only a build with the browser's release key can start one.
async fn an_open_card_without_the_fact_does_not_stand_for_one_with_it() {
    let mut fixture = Fixture::new();
    let session = Session::primary("c-two-cards", AGENT).asking();
    let route = opened(&mut fixture, session).await;
    let service = cingulate_answer::cingulate::ScriptedCarrier::default();
    let planes = service.install(fixture.planes.clone());
    let ask = async || {
        // A lasting change is never offered for all sites, so only the fact differs.
        let body = json!({"name":"browser_use","arguments":{
            "action":"open_grant","origins":[PUBLIC],"hazards":[],"severity_tier":4}});
        let corr = {
            let mut next = route.next_corr.lock().unwrap();
            *next += 1;
            *next
        };
        let frame = Frame::build_with_version(
            PROTOCOL_VERSION,
            FrameType::Request,
            Flags::new(false, Priority::Interactive, false),
            route.channel,
            1,
            corr,
            serde_json::to_vec(&body).unwrap(),
        )
        .unwrap();
        let (writer, mut frames) = mpsc::channel(8);
        cerebellum::handle_frame_for_test(frame, &writer, &planes)
            .await
            .unwrap();
        let reply: Value = serde_json::from_slice(&frames.recv().await.unwrap().body).unwrap();
        let reply = reply.get("structuredContent").unwrap_or(&reply);
        assert_eq!(reply["outcome"], "consent_pending", "{reply}");
        service.questions()
    };
    assert_eq!(ask().await.len(), 1);
    assert_eq!(
        ask().await.len(),
        1,
        "the same request shares the open card"
    );

    embeds(&fixture, &[(ROUTER, "http://192.168.1.1/")]);
    let read = json!({"mode": "actionable"});
    fixture.call(&route, "browser.snapshot", read).await;
    let cards = ask().await;
    assert_eq!(cards.len(), 2);
    assert!(!says_so(&cards[0]) && says_so(&cards[1]), "{cards:?}");
    assert_eq!(option_ids(&cards[0]), option_ids(&cards[1]));
    assert_eq!(ask().await.len(), 2);
}

/// The page itself comes from the person's network. Then it shows nothing "also", but a
/// yes for all public sites doesn't help either.
#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))] // On Windows only a build with the browser's release key can start one.
async fn a_public_name_at_a_local_address_loses_all_sites_without_the_fact() {
    let mut fixture = Fixture::new();
    fixture.seed(AGENT, GrantSubject::AllSites, 3, &[]);
    let session = Session::primary("c-rebound", AGENT).asking();
    let route = opened(&mut fixture, session).await;
    *fixture.browser.address.lock().unwrap() = "10.0.0.7".parse().ok();
    let mut cards = Vec::new();
    let decline = json!({"decision": "deny"});
    let picture = fixture
        .call_answering(&route, "browser.screenshot", json!({}), decline, |card| {
            cards.push(card.clone())
        })
        .await;
    assert!(picture["image"].is_null(), "{picture}");
    assert_eq!(cards.len(), 1);
    assert_eq!(option_ids(&cards[0]), WITHOUT_ALL_SITES);
    assert!(!says_so(&cards[0]), "{}", cards[0]);
}

// ---------------------------------------------------------------------------
// Pages that are there only while the picture is taken
// ---------------------------------------------------------------------------

/// Chrome for the production driver. While it takes the first picture, the page shows
/// something for a moment, and that picture is too heavy, so a second one follows.
#[derive(Default)]
pub(super) struct Pipe {
    during_first_picture: Vec<Value>,
    /// New frames appear and are gone again during each picture up to this one.
    new_frames_until: usize,
    /// The visible area is wider after the first picture.
    grows: bool,
    pictures: usize,
    /// The methods of all commands so far.
    commands: Arc<Mutex<Vec<String>>>,
    reads: VecDeque<Vec<u8>>,
}

pub(super) type Driver = CdpNavigationDriver<Pipe>;

impl Pipe {
    fn queue(&mut self, message: Value) {
        let mut bytes = serde_json::to_vec(&message).unwrap();
        bytes.push(0);
        self.reads.push_back(bytes);
    }
}

impl CdpPipeIo for Pipe {
    fn write_frame(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        let command: Value = serde_json::from_slice(&bytes[..bytes.len() - 1]).unwrap();
        let method = command["method"].as_str().unwrap();
        self.commands.lock().unwrap().push(method.to_owned());
        let result = match method {
            "Target.createTarget" => json!({"targetId": "target"}),
            "Target.attachToTarget" => json!({"sessionId": "session"}),
            "Page.getFrameTree" => json!({"frameTree": {"frame": {
                "id": "target", "loaderId": "loader", "url": format!("{PUBLIC}/"),
                "securityOrigin": PUBLIC,
            }}}),
            "Page.getLayoutMetrics" => json!({"cssVisualViewport": {
                "offsetX": 0.0, "offsetY": 0.0, "pageX": 0.0, "pageY": 0.0,
                "clientWidth": if self.grows && self.pictures > 0 { 2.0 } else { 1.0 },
                "clientHeight": 1.0, "scale": 1.0,
            }}),
            "Runtime.evaluate" => json!({"result": {"value": 1.0}}),
            "Page.captureScreenshot" => {
                for event in std::mem::take(&mut self.during_first_picture) {
                    self.queue(event);
                }
                self.pictures += 1;
                if self.pictures <= self.new_frames_until {
                    for event in unheard_frame() {
                        self.queue(event);
                    }
                }
                if self.pictures == 1 {
                    json!({"data": "A".repeat(2_000)})
                } else {
                    json!({"data": ONE_BY_ONE_PNG_B64})
                }
            }
            _ => json!({}),
        };
        let mut reply = json!({"id": command["id"], "result": result});
        if let Some(session) = command.get("sessionId") {
            reply["sessionId"] = session.clone();
        }
        self.queue(reply);
        Ok(())
    }

    fn read(&mut self, destination: &mut [u8]) -> std::io::Result<PipeRead> {
        let Some(bytes) = self.reads.pop_front() else {
            return Ok(PipeRead::WouldBlock);
        };
        destination[..bytes.len()].copy_from_slice(&bytes);
        Ok(PipeRead::Bytes(bytes.len()))
    }
}

/// A frame loads this page and is removed again.
fn comes_and_goes(origin: &str, security_origin: &str, address: Option<&str>) -> Vec<Value> {
    let event = |method: &str, params: Value| json!({"method": method, "sessionId": "session", "params": params});
    let url = format!("{origin}/");
    let mut events = Vec::new();
    if let Some(address) = address {
        events.push(event(
            "Network.responseReceived",
            json!({"requestId": "request", "frameId": "child", "loaderId": "child-loader",
                "type": "Document", "response": {"url": url, "status": 200, "statusText": "OK",
                "headers": {}, "remoteIPAddress": address}}),
        ));
    }
    events.push(event(
        "Page.frameNavigated",
        json!({"frame": {"id": "child", "parentId": "target", "loaderId": "child-loader",
            "url": url, "securityOrigin": security_origin}}),
    ));
    let removed = json!({"frameId": "child", "reason": "remove"});
    events.push(event("Page.frameDetached", removed));
    events
}

#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))] // On Windows only a build with the browser's release key can start one.
async fn a_local_page_shown_only_during_a_picture_refuses_it() {
    let advertisement = || {
        let mut events = comes_and_goes(ADVERTISEMENT, ADVERTISEMENT, Some("93.184.215.14"));
        events.extend(comes_and_goes(ADVERTISEMENT, "null", None));
        events
    };
    // What Chrome shows instead of a local page that it blocked itself.
    let blocked = comes_and_goes("chrome-error://chromewebdata", "null", None);
    for (case, events, refused) in [
        ("nothing", Vec::new(), false),
        ("advertisements", advertisement(), false),
        ("a page that Chrome blocked", blocked, false),
        (
            "a page known by its name",
            comes_and_goes("http://router.lan", "http://router.lan", None),
            true,
        ),
        (
            "a sandboxed page",
            comes_and_goes(ROUTER, "null", None),
            true,
        ),
        (
            "a public name at a local address",
            comes_and_goes(ADVERTISEMENT, ADVERTISEMENT, Some("192.168.1.1")),
            true,
        ),
    ] {
        for permitted in [false, true] {
            let mut fixture = Fixture::new();
            if permitted {
                fixture.seed(AGENT, GrantSubject::Origin(PUBLIC.into()), 2, &[]);
            }
            let session = Session::primary("c-moment", AGENT).asking();
            let route = opened(&mut fixture, session).await;
            let pipe = Pipe {
                during_first_picture: events.clone(),
                ..Pipe::default()
            };
            let driver = Driver::new(pipe, CdpTransport::new(), CdpFrameDecoder::default());
            *fixture.browser.driver.lock().unwrap() = Some(driver);
            let mut cards = 0;
            let decline = json!({"decision": "deny"});
            let limit = json!({"max_bytes": 1_000});
            let picture = fixture
                .call_answering(&route, "browser.screenshot", limit, decline, |_| cards += 1)
                .await;
            let refused = refused && !permitted;
            let case = format!("{case}, permitted: {permitted}: {picture}");
            assert_eq!(picture["image"].is_object(), !refused, "{case}");
            assert_eq!(cards, usize::from(refused), "{case}");
        }
    }
}

/// A frame in a process of its own appears and is gone again. What it loads in between
/// comes in its own session, which Chrome says nothing about until it is asked to.
fn unheard_frame() -> Vec<Value> {
    let event = |method: &str, params: Value| json!({"method": method, "sessionId": "session", "params": params});
    vec![
        event(
            "Target.attachedToTarget",
            json!({"sessionId": "child-session", "waitingForDebugger": false,
                "targetInfo": {"targetId": "child", "type": "iframe"}}),
        ),
        event(
            "Target.detachedFromTarget",
            json!({"sessionId": "child-session", "targetId": "child"}),
        ),
    ]
}

/// Nobody knows whether such a frame went on to a local page while the picture was taken,
/// so that picture isn't used. But no local page was seen either, so there is no card that
/// says the page shows one.
#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))] // On Windows only a build with the browser's release key can start one.
async fn a_picture_with_a_frame_that_was_not_listened_to_is_taken_again() {
    // The first picture is always too heavy, so the first try takes two and each further
    // one takes one. A page that is still loading its advertisements adds frames during
    // two tries in a row, and it gets its picture with the third. One that goes on beyond
    // that is refused.
    for (case, new_frames_until, permitted, pictures, shown) in [
        ("no new frame", 0, false, 2, true),
        ("during the first try", 1, false, 3, true),
        ("during the first two tries", 3, false, 4, true),
        ("always", usize::MAX, false, 4, false),
        ("always, with a yes for the site", usize::MAX, true, 2, true),
    ] {
        let mut fixture = Fixture::new();
        if permitted {
            fixture.seed(AGENT, GrantSubject::Origin(PUBLIC.into()), 2, &[]);
        }
        let session = Session::primary("c-unheard", AGENT).asking();
        let route = opened(&mut fixture, session).await;
        let commands = Arc::default();
        let pipe = Pipe {
            new_frames_until,
            commands: Arc::clone(&commands),
            ..Pipe::default()
        };
        let driver = Driver::new(pipe, CdpTransport::new(), CdpFrameDecoder::default());
        *fixture.browser.driver.lock().unwrap() = Some(driver);
        let mut cards = 0;
        let decline = json!({"decision": "deny"});
        let limit = json!({"max_bytes": 1_000});
        let picture = fixture
            .call_answering(&route, "browser.screenshot", limit, decline, |_| cards += 1)
            .await;
        let case = format!("{case}: {picture}");
        assert_eq!(picture["image"].is_object(), shown, "{case}");
        if !shown {
            assert_eq!(picture["outcome"], "not_settled", "{case}");
        }
        assert_eq!(cards, 0, "{case}");
        let taken = commands.lock().unwrap();
        let taken = taken
            .iter()
            .filter(|name| *name == "Page.captureScreenshot");
        assert_eq!(taken.count(), pictures, "{case}");
    }
}

/// Whoever asked for a picture named no point on one, so the refusal mustn't speak of
/// coordinates.
#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))] // On Windows only a build with the browser's release key can start one.
async fn a_page_that_keeps_changing_gives_no_picture_and_says_so() {
    let new_frames = Pipe {
        new_frames_until: usize::MAX,
        ..Pipe::default()
    };
    let new_size = Pipe {
        grows: true,
        ..Pipe::default()
    };
    for (case, pipe) in [("new frames", new_frames), ("a new size", new_size)] {
        let mut fixture = Fixture::new();
        let session = Session::primary("c-changing", AGENT).asking();
        let route = opened(&mut fixture, session).await;
        let driver = Driver::new(pipe, CdpTransport::new(), CdpFrameDecoder::default());
        *fixture.browser.driver.lock().unwrap() = Some(driver);
        let mut cards = 0;
        let decline = json!({"decision": "deny"});
        let reply = fixture
            .call_answering(&route, "browser.screenshot", json!({}), decline, |_| {
                cards += 1
            })
            .await;
        let case = format!("{case}: {reply}");
        assert_eq!(reply["outcome"], "not_settled", "{case}");
        assert_eq!(reply["remedy"], KEPT_CHANGING, "{case}");
        assert!(reply.get("detail").is_none(), "{case}");
        assert!(!reply.to_string().to_lowercase().contains("coordinates"));
        assert_eq!(cards, 0, "{case}");
        assert!(fixture.planes.browser.result_schema_findings().is_empty());
    }
}
