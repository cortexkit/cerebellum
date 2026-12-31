//! An app whose program or library was replaced on disk while it ran. Waiting
//! or reading once more can't help, so every reply sends the agent to the
//! person instead.

use std::sync::atomic::AtomicBool;

use super::*;

const REMEDY: &str = "The app was updated while it was open, so it can't be used until it starts again. Ask the person to close and open it.";

static UPDATED: AtomicBool = AtomicBool::new(false);

fn proof_until_the_update(pid: u32) -> Result<VerifiedApp, IdentityRefusal> {
    if UPDATED.load(Ordering::SeqCst) {
        Err(IdentityRefusal::ImageReplacedSinceLaunch)
    } else {
        fixture_proof(pid)
    }
}

#[tokio::test]
async fn an_app_updated_while_open_is_named_in_every_reply() {
    for kind in [SessionKind::X11, SessionKind::Wayland] {
        UPDATED.store(false, Ordering::SeqCst);
        let bus = TestAtspiBus::start().await;
        let editor = bus.app("Semantic Editor").await;
        let (planes, _) = rig_with(
            kind,
            bus.selected.clone(),
            false,
            Environment::new(),
            false,
            |session| pretend_app_identity(session, proof_until_the_update),
        );
        let target = json!({"target":"Semantic Editor"});
        let read = wire_observing_consent(&planes, "read_state", target.clone(), || {}).await;
        let button = element(&read, "Apply");
        let entry = element(&read, "Message");

        let baseline = editor.effects.polls.load(Ordering::SeqCst);
        let started = std::time::Instant::now();
        let update = async {
            poll_started(&editor.effects, baseline).await;
            UPDATED.store(true, Ordering::SeqCst);
        };
        let (waited, ()) = tokio::join!(
            wire(&planes, "wait", wait_args("Semantic Editor", 30_000)),
            update
        );
        assert_eq!(waited["outcome"], "indeterminate", "{waited}");
        assert!(
            started.elapsed() < Duration::from_secs(15),
            "the wait went on although no later read could succeed"
        );

        let posts = editor.effects.posts.load(Ordering::SeqCst);
        let mut replies = vec![waited];
        for (action, arguments) in [
            ("wait", wait_args("Semantic Editor", 500)),
            ("read_state", target),
            ("press_element", json!({"element_id":button})),
            (
                "write_text",
                json!({"element_id":entry,"text":"blocked","write_mode":"replace_value"}),
            ),
        ] {
            replies.push(wire(&planes, action, arguments).await);
        }
        for reply in replies {
            assert_eq!(reply["reason"], "image_replaced_since_launch", "{reply}");
            assert_eq!(reply["remedy"], REMEDY, "{reply}");
            let shown = cerebellum::for_tests::encode_tool_result(reply).unwrap();
            let shown = String::from_utf8(shown).unwrap();
            assert!(shown.contains(REMEDY), "{shown}");
        }
        assert_eq!(editor.effects.posts.load(Ordering::SeqCst), posts);
    }
}
