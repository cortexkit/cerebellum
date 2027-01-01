use super::*;
use crate::private_content_marks_tests::head_stamp;
use cerebellum_core::format_floor::FORMAT_FLOOR_FILE;
use std::fs;

const SECOND: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const OTHER: &str = "agent-y";
const DAY_MS: u64 = 24 * 60 * 60 * 1000;

fn request(cut: &str, owner: &str) -> Value {
    json!({"cutId":cut,"refs":[{"ref_kind":"agent","ref":owner}]})
}

fn checkpoint(planes: &Planes) -> PathBuf {
    planes
        .agent_data
        .checkpoint_path_for_test()
        .as_ref()
        .unwrap()
        .clone()
}

pub(super) fn marks_path(home: &Scratch) -> PathBuf {
    home.0.join("private-content/marks.json")
}

pub(super) fn open(home: &Scratch, door: &Arc<FakeDoor>, now: u64) -> Planes {
    let mut receiver = durable_planes(home, door);
    receiver.private_content = Arc::new(PrivateContent::open_at(marks_path(home), now));
    receiver
        .private_content
        .set_write_deadline(crate::test_support::HANG_GUARD);
    receiver
        .agent_data
        .publish_view_at_start(&receiver.private_content);
    receiver
}

fn image(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

pub(super) async fn seed(planes: &Planes, owner: &str, source: Source) {
    assert!(
        planes
            .private_content
            .import_agent(owner, &BTreeSet::from([source]))
            .await
    );
}

#[tokio::test]
async fn source_fail_closed_and_live_run_become_permanent_without_copying_sessions_or_expired_runs()
{
    use crate::private_content_marks_tests::{bind_tool_scope, query_scopes};
    let door = Arc::new(FakeDoor::default());
    let home = Scratch::new();
    let now = crate::wall_clock_ms();
    let source = open(&home, &door, now);
    let live = head_stamp("source-live-run", AGENT);
    let expired = head_stamp("source-expired-run", AGENT);
    let unrelated = head_stamp("unrelated-owner", OTHER);
    for (stamp, category, at) in [
        (&expired, Source::SignedInSite, now - DAY_MS - 1),
        (&live, Source::PersonBrowser, now),
    ] {
        source
            .private_content
            .mark_exact_at(stamp, Retention::Run, category, at)
            .await;
    }
    let floor = marks_path(&home).with_file_name(FORMAT_FLOOR_FILE);
    fs::write(floor, b"unreadable floor").unwrap();
    source
        .private_content
        .mark_exact_at(&unrelated, Retention::Run, Source::DesktopApp, now)
        .await;
    assert_eq!(source.private_content.health(), "unreadable");
    let prepared = call(&source, "agent_data.prepare", params()).await;
    seal(&door, CUT, &prepared);
    assert_eq!(
        image(&checkpoint(&source))["cuts"][CUT]["payloads"],
        json!({
            (AGENT):{"v":1,"agent_id":AGENT,"sources":["person_browser","unattributed"]}
        })
    );

    let target = Scratch::new();
    let receiver = open(&target, &door, now);
    seed(&receiver, AGENT, Source::DesktopApp).await;
    let local_run = head_stamp("receiver-live-run", AGENT);
    receiver
        .private_content
        .mark_exact_at(&local_run, Retention::Run, Source::SignedInSite, now)
        .await;
    let private = fs::read(marks_path(&target)).unwrap();
    let probe = head_stamp("viewer-session", AGENT);
    receiver.routes.insert(2, 1, bind_tool_scope(&probe));
    let path = checkpoint(&receiver);
    call(&receiver, "agent_data.import", params()).await;
    assert_eq!(
        query_scopes(&receiver, &probe, None).await["sources"],
        json!(["desktop_app"])
    );
    assert!(image(&path).get("last").is_none());
    call(&receiver, "agent_data.activate", params()).await;
    assert_eq!(query_scopes(&receiver, &probe, None).await, closed_answer());
    let saved = image(&path);
    assert_eq!(
        saved["activated"],
        json!({(AGENT):["person_browser","unattributed"]})
    );
    assert_eq!(
        saved["last"],
        json!({(AGENT):["person_browser","desktop_app","unattributed"]})
    );
    assert_eq!(answer_for(&receiver, OTHER)["private_content"], false);
    assert_eq!(fs::read(marks_path(&target)).unwrap(), private);
    receiver.private_content.shut_down_cleanly_at(now);
    drop(receiver);

    let receiver = open(&target, &door, now + DAY_MS + 1);
    receiver.routes.insert(2, 1, bind_tool_scope(&probe));
    assert_eq!(query_scopes(&receiver, &probe, None).await, closed_answer());
    assert_eq!(
        receiver
            .private_content
            .export_agent_at(AGENT, now + DAY_MS + 1),
        BTreeSet::from([
            Source::PersonBrowser,
            Source::DesktopApp,
            Source::Unattributed
        ])
    );
    let later = request(SECOND, AGENT);
    let prepared = call(&receiver, "agent_data.prepare", later.clone()).await;
    call(&receiver, "agent_data.export", later).await;
    let session = prepared["items"][0]["sessionRef"].as_str().unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&door.streams.lock().unwrap()[session]).unwrap(),
        json!({
            "v":1,"agent_id":AGENT,"sources":["person_browser","desktop_app","unattributed"]
        })
    );
}
