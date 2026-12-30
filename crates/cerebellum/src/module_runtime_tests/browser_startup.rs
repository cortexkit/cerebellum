use super::*;
use crate::{
    browser_choice::resolution::{ResolutionWorkers, TEST_LOCK},
    management_dispatch::browser_detect::tests::{
        inject, planes, query, query_reply, status, view,
    },
};
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use tokio::{io::DuplexStream, sync::oneshot, time};

const WAIT: Duration = Duration::from_secs(8);

fn module_config() -> ModuleConfig {
    ModuleConfig {
        connection_file_path: PathBuf::from("fixture"),
        module_id: "cerebellum".into(),
        health: HealthConfig::default(),
        agent_cursor: false,
        browser: Default::default(),
    }
}

fn get_reply(mut view: ConfigView) -> Value {
    let response = if view.status == ConfigStatus::Pending {
        view.attempt = Some(42);
        ConfigGetReply::new(None, Some(view))
    } else {
        ConfigGetReply::new(Some(view), None)
    };
    serde_json::to_value(response).unwrap()
}

async fn daemon_reply(stream: &mut DuplexStream, request: &Frame, value: Value) {
    write_frame(
        stream,
        &frame(FrameType::Response, 0, 0, request.header.corr, value),
    )
    .await
    .unwrap();
}

async fn health(
    stream: &mut DuplexStream,
    outgoing: &mut mpsc::Receiver<Frame>,
    corr: u64,
) -> Value {
    write_frame(
        stream,
        &frame(FrameType::Request, 0, 0, corr, json!({"op":"health.check"})),
    )
    .await
    .unwrap();
    let reply = outgoing.recv().await.unwrap();
    assert_eq!(reply.header.corr, corr);
    assert_eq!(reply.header.ty, FrameType::Response);
    body(&reply)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Early {
    Ready,
    SettingsHeld,
    PreparationHeld,
    Capacity,
    Overflow,
}

async fn check_early(case: Early) {
    let _serial = TEST_LOCK.lock().await;
    let supported = crate::browser_build_admits();
    let workers = ResolutionWorkers::shared();
    let automatic = case == Early::Ready;
    let count = match case {
        Early::Capacity => DISPATCH_LOOKAHEAD_FRAMES,
        Early::Overflow => DISPATCH_LOOKAHEAD_FRAMES + 1,
        _ => 1,
    } as u64;
    let (mut reader, mut daemon) = tokio::io::duplex(8192);
    let mut incoming = Incoming::new(&mut reader, read_one);
    let (writer, mut outgoing) = mpsc::channel(64);
    let session = Session::new(PROTOCOL_VERSION);
    let control = ConnectionControl {
        settings: Some(&session),
        ..Default::default()
    };
    let mut waiting = VecDeque::new();
    let mut preparing = None;
    let (preparing_entered, entered) = oneshot::channel();
    let (allow_preparation, preparation_gate) = std::sync::mpsc::channel();
    let (queued, order) = oneshot::channel();
    let reads = Arc::new(AtomicUsize::new(0));
    let startup = prepare_startup(
        &writer,
        Some(&session),
        Some(declaration()),
        module_config(),
        &mut preparing,
        {
            let reads = reads.clone();
            move |config, live| {
                preparing_entered.send(()).unwrap();
                preparation_gate.recv().unwrap();
                let mut planes = planes(config.browser.clone());
                if supported {
                    inject(&mut planes, supported, move |_, _| {
                        reads.fetch_add(1, SeqCst);
                        Ok(())
                    });
                }
                apply_live(&planes, live);
                planes
            }
        },
    );
    let server = async {
        let (config, planes, _) = wait_for_startup(
            &mut incoming,
            &writer,
            control,
            "cerebellum",
            &mut waiting,
            startup,
        )
        .await
        .unwrap()
        .expect("startup completes");
        let mut report = Report::of(&HealthState::new());
        control.annotate_health(&mut report);
        assert!(!serde_json::to_string(&report.response)
            .unwrap()
            .contains("settings_view_missing"));
        assert_eq!(planes.launch_service.is_some(), automatic && supported);
        queued
            .send(
                waiting
                    .iter()
                    .map(|frame| frame.header.corr)
                    .collect::<Vec<_>>(),
            )
            .unwrap();
        Box::pin(serve_registered(
            incoming,
            waiting,
            writer.clone(),
            &config,
            planes,
            control,
        ))
        .await
        .unwrap();
    };
    let driver = async {
        let declare = next_settings_request(&mut outgoing, "config.declare").await;
        daemon_reply(&mut daemon, &declare, json!({"op":"config.declare"})).await;
        let get = next_settings_request(&mut outgoing, "config.get").await;
        for corr in 1..=count {
            write_frame(&mut daemon, &query(corr)).await.unwrap();
        }
        let expect_refusals = async |outgoing: &mut mpsc::Receiver<Frame>| {
            for corr in 1..=count {
                let early = outgoing.recv().await.unwrap();
                assert_eq!(early.header.corr, corr);
                assert_eq!(early.header.ty, FrameType::Error);
                assert_eq!(body(&early)["code"], "not_ready");
            }
        };
        if case == Early::Overflow {
            expect_refusals(&mut outgoing).await;
        }
        let report = health(&mut daemon, &mut outgoing, 100).await;
        assert!(report["detail"]
            .as_str()
            .unwrap()
            .contains("settings_view_missing"));
        assert_eq!(reads.load(SeqCst), 0);
        if case == Early::SettingsHeld {
            time::pause();
            time::advance(STARTUP_WAIT + Duration::from_millis(1)).await;
            expect_refusals(&mut outgoing).await;
            time::resume();
        }
        daemon_reply(
            &mut daemon,
            &get,
            get_reply(view(
                automatic.then_some("automatic"),
                ConfigStatus::Unstamped,
            )),
        )
        .await;
        entered.await.unwrap();
        let report = health(&mut daemon, &mut outgoing, 101).await;
        assert!(report["detail"]
            .as_str()
            .unwrap()
            .contains("settings_view_missing"));
        assert_eq!(reads.load(SeqCst), 0);
        if case == Early::PreparationHeld {
            time::pause();
            time::advance(STARTUP_WAIT + Duration::from_millis(1)).await;
            expect_refusals(&mut outgoing).await;
            time::resume();
        }
        allow_preparation.send(()).unwrap();

        let queued = order.await.unwrap();
        if matches!(case, Early::Ready | Early::Capacity) {
            assert_eq!(queued, (1..=count).collect::<Vec<_>>());
            let expected = status(if !automatic {
                "off"
            } else if supported {
                "detected"
            } else {
                "unsupported"
            });
            let mut replies = std::collections::BTreeSet::new();
            for _ in 0..count {
                let reply = outgoing.recv().await.unwrap();
                assert_eq!(reply.header.ty, FrameType::Response);
                assert_eq!(body(&reply), expected);
                assert!(
                    replies.insert(reply.header.corr),
                    "duplicate terminal reply"
                );
            }
            assert_eq!(replies, (1..=count).collect());
        } else {
            assert!(queued.is_empty());
            // A new call proves the dispatcher is now serving; none of the
            // refused correlations may appear after the startup gate opens.
            write_frame(&mut daemon, &query(102)).await.unwrap();
            let reply = outgoing.recv().await.unwrap();
            assert_eq!(reply.header.ty, FrameType::Response);
            assert_eq!(reply.header.corr, 102);
            assert_eq!(body(&reply), status("off"));
        }
        health(&mut daemon, &mut outgoing, 103).await;
        assert!(outgoing.try_recv().is_err());
        assert_eq!(reads.load(SeqCst), usize::from(automatic && supported));
        drop(daemon);
    };
    time::timeout(WAIT, async { tokio::join!(server, driver) })
        .await
        .unwrap();
    time::timeout(WAIT, workers.wait_until_idle())
        .await
        .unwrap();
}

#[tokio::test]
async fn detect_waits_for_settings_preparation_and_mark_applied() {
    check_early(Early::Ready).await;
}

#[tokio::test]
async fn early_detect_is_not_replayed_when_settings_or_preparation_misses_the_deadline() {
    check_early(Early::SettingsHeld).await;
    check_early(Early::PreparationHeld).await;
}

#[tokio::test]
async fn detect_backlog_at_capacity_is_served_but_one_more_refuses_it_all() {
    check_early(Early::Capacity).await;
    check_early(Early::Overflow).await;
}

async fn restart_from(candidate: ConfigView, reads: &Arc<AtomicUsize>) -> Planes {
    let (writer, mut outgoing) = mpsc::channel(8);
    let session = Session::new(PROTOCOL_VERSION);
    let mut preparing = None;
    let server = prepare_startup(
        &writer,
        Some(&session),
        Some(declaration()),
        module_config(),
        &mut preparing,
        {
            let reads = reads.clone();
            move |config, live| {
                let mut planes = planes(config.browser.clone());
                if crate::browser_build_admits() {
                    inject(&mut planes, true, move |_, _| {
                        reads.fetch_add(1, SeqCst);
                        Ok(())
                    });
                }
                apply_live(&planes, live);
                planes
            }
        },
    );
    let daemon = async {
        let declare = next_settings_request(&mut outgoing, "config.declare").await;
        answer_settings(&session, &declare, json!({"op":"config.declare"}));
        let get = next_settings_request(&mut outgoing, "config.get").await;
        answer_settings(&session, &get, get_reply(candidate));
    };
    let (prepared, ()) = time::timeout(WAIT, async { tokio::join!(server, daemon) })
        .await
        .unwrap();
    let (_, planes, _) = prepared.unwrap();
    planes
}

/// A delivered view whose idle timeout tells the applied delivery apart from
/// a later staged edit, which uses a different one.
fn view_with_idle(mode: Option<&str>, status: ConfigStatus, idle_minutes: u64) -> ConfigView {
    let mut view = view(mode, status);
    view.effective["browser"]["browser_idle_timeout_minutes"] = json!(idle_minutes);
    view
}

async fn stage_browser_edit(planes: &Planes, mode: &str, result: &str) {
    let (writer, mut outgoing) = mpsc::channel(8);
    let session = Session::new(PROTOCOL_VERSION);
    session.mark_applied();
    let server = session.live(&writer, None, |live| apply_live(planes, live), || {});
    let daemon = async {
        assert!(session.take(&frame(
            FrameType::Push,
            0,
            0,
            0,
            json!({
                "op":"config.changed", "generation":1, "fields":["/browser/mode"]
            })
        )));
        let get = next_settings_request(&mut outgoing, "config.get").await;
        answer_settings(
            &session,
            &get,
            get_reply(view_with_idle(Some(mode), ConfigStatus::Pending, 20)),
        );
        let report = next_settings_request(&mut outgoing, "config.applied").await;
        assert_eq!(body(&report)["attempt"], 42);
        assert_eq!(body(&report)["result"], result);
        answer_settings(&session, &report, json!({"op":"config.applied"}));
    };
    time::timeout(WAIT, async {
        tokio::select! { () = server => panic!("settings watcher exited"), () = daemon => {} }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn detect_and_launch_keep_the_applied_browser_choice_until_restart() {
    let _serial = TEST_LOCK.lock().await;
    let reads = Arc::new(AtomicUsize::new(0));
    let supported = crate::browser_build_admits();
    let check = |planes: Planes, automatic: bool| async move {
        assert_eq!(planes.launch_service.is_some(), automatic && supported);
        assert_eq!(
            planes
                .browser_config
                .as_ref()
                .map(|config| config.browser_idle_timeout_ms),
            automatic.then_some(420_000)
        );
        let reply = query_reply(&planes).await;
        assert_eq!(
            body(&reply),
            status(if !automatic {
                "off"
            } else if supported {
                "detected"
            } else {
                "unsupported"
            })
        );
        planes
    };

    for delivery in [
        ConfigStatus::Unstamped,
        ConfigStatus::Active,
        ConfigStatus::Pending,
    ] {
        let off = restart_from(view_with_idle(None, delivery.clone(), 7), &reads).await;
        stage_browser_edit(&off, "automatic", "ack").await;
        stage_browser_edit(&off, "Automatic", "nack").await;
        check(off, false).await;

        let automatic = restart_from(
            view_with_idle(Some("automatic"), delivery.clone(), 7),
            &reads,
        )
        .await;
        let automatic = check(automatic, true).await;
        stage_browser_edit(&automatic, "off", "ack").await;
        stage_browser_edit(&automatic, "auto", "nack").await;
        check(automatic, true).await;

        let off = restart_from(view_with_idle(Some("off"), delivery, 7), &reads).await;
        check(off, false).await;
    }
    assert_eq!(reads.load(SeqCst), if supported { 6 } else { 0 });
    time::timeout(WAIT, ResolutionWorkers::shared().wait_until_idle())
        .await
        .unwrap();
}

/// Settings as they arrive decide whether an app that was used without a card may
/// still be used, also when the newest ones can't be read.
#[tokio::test]
async fn delivered_settings_decide_whether_an_app_counts_without_a_card() {
    use crate::computer_grants::{ConsentContext, GrantCaller, GrantNeed, SignedByFixtureTeam};
    use crate::CancelHandle;

    let mut planes = planes(Default::default());
    let store = Arc::new(crate::agent_grants::AgentGrants::in_memory(Some(
        "machine".into(),
    )));
    planes.management = Arc::new(
        crate::management::ManagementPlane::new(Arc::new(
            crate::computer_capability::apps::PlatformResolver::new(),
        ))
        .with_agent_grants(store.clone()),
    );
    let computer_grants = planes.management.apps.computer_grants();
    let caller = GrantCaller::new("fixture-conversation".into(), "agent".into(), true);
    let mut context = ConsentContext::without_carrier(caller);
    // A call can have read "signed apps" before the store gets newer settings.
    context.approvals.signed_apps = true;
    let need = GrantNeed::App {
        bundle_identity: "com.example.editor".into(),
        display_name: "Editor".into(),
        code: Arc::new(SignedByFixtureTeam),
    };
    let (writer, mut outgoing) = mpsc::channel(8);
    let session = Session::new(PROTOCOL_VERSION);
    session.mark_applied();
    let done = tokio::sync::Notify::new();
    let server = session.live(
        &writer,
        None,
        |live| {
            apply_live(&planes, live);
            done.notify_one();
        },
        || {
            settings_unreadable(&planes);
            done.notify_one();
        },
    );
    let daemon = async {
        for (setting, counts) in [
            ("signed_apps", true),
            ("neither", false),
            ("signed_apps", true),
            ("each_app", false),
        ] {
            assert!(session.take(&frame(
                FrameType::Push,
                0,
                0,
                0,
                json!({"op":"config.changed", "generation":1, "fields":["/computer_use/app_approval"]})
            )));
            let get = next_settings_request(&mut outgoing, "config.get").await;
            let mut view = view(None, ConfigStatus::Active);
            view.effective["computer_use"]["app_approval"] = json!(setting);
            answer_settings(&session, &get, get_reply(view));
            done.notified().await;
            let admission = computer_grants
                .require(&need, &context, &CancelHandle::pending())
                .await;
            assert_eq!(admission.is_ok(), counts, "{setting}: {admission:?}");
            let rows = store.live_rows(None, store.now_ms()).unwrap();
            assert_eq!(rows.len(), usize::from(counts), "{setting}");
        }
        // No answer that can be used: a switch back could be hidden behind it.
        store.apply_app_approval(crate::agent_grants::AppApproval::SignedApps);
        assert!(session.take(&frame(
            FrameType::Push,
            0,
            0,
            0,
            json!({"op":"config.changed", "generation":2, "fields":["/computer_use/app_approval"]})
        )));
        let get = next_settings_request(&mut outgoing, "config.get").await;
        answer_settings(
            &session,
            &get,
            json!({"op":"config.get", "active":"unknown"}),
        );
        done.notified().await;
        assert!(computer_grants
            .require(&need, &context, &CancelHandle::pending())
            .await
            .is_err());
    };
    time::timeout(WAIT, async {
        tokio::select! { () = server => panic!("settings watcher exited"), () = daemon => {} }
    })
    .await
    .unwrap();
}
