use super::*;
use crate::{
    management_dispatch::mail_source::{ADDRESSES, BATCH, GAP, STATE, WATCH},
    test_support::mail_source_vectors::Samples,
};

const NOW: u64 = 12_000;
const BOUND_REGISTRY: u16 = 11;
const BOUND_BASAL: u16 = 12;

async fn capture(
    samples: &mut Samples,
    rig: &Rig,
    case: &str,
    channel: u16,
    method: &str,
    params: Json,
    kind: FrameType,
) -> Json {
    let request = frame(channel, 1, method, params);
    let body = serde_json::from_slice(&request.body).unwrap();
    let (_writer, mut reader) = rig.start(request).await;
    let reply = recv(&mut reader).await;
    assert_eq!((reply.header.ty, reply.header.corr), (kind, 1), "{case}");
    let reply: Json = serde_json::from_slice(&reply.body).unwrap();
    let caller = match channel {
        DESKTOP => "desktop",
        BASAL | BOUND_BASAL => "automations",
        REGISTRY | BOUND_REGISTRY => "registry",
        _ => unreachable!(),
    };
    samples.push(case, caller, body, reply.clone());
    reply
}

#[tokio::test]
async fn mail_source_vectors_addresses() {
    let registry = Registry::new(&[], &[]).await;
    let rig = served(&registry, vec![], NOW);
    let mut samples = Samples::default();
    for (case, channel) in [
        ("two-accounts", DESKTOP),
        ("two-accounts-registry", REGISTRY),
        ("duplicate-address", DESKTOP),
        ("renamed-account", DESKTOP),
        ("unreadable-account", DESKTOP),
        ("permission-not-requested", DESKTOP),
        ("mail-closed", DESKTOP),
        ("no-accounts", DESKTOP),
    ] {
        rig.trial.change(|mail| match case {
            "duplicate-address" => {
                mail.assigned_accounts[1].addresses = Property::Value(vec![Some(ADDRESS.into())]);
                for account in &mut mail.assigned_accounts {
                    account.name = Property::Value("Office".into());
                }
            }
            "renamed-account" => {
                mail.assigned_accounts[0].name = Property::Value("Orders".into());
            }
            "unreadable-account" => {
                mail.assigned_accounts[0].enabled = Property::Unreadable;
                mail.assigned_accounts.truncate(1);
            }
            "permission-not-requested" => mail.permission = Some(State::NotAskedYet),
            "mail-closed" => mail.process = 0,
            "no-accounts" => {
                mail.process = 1;
                mail.permission = Some(State::Ready);
                mail.assigned_accounts.clear();
            }
            _ => (),
        });
        capture(
            &mut samples,
            &rig,
            case,
            channel,
            ADDRESSES,
            json!({}),
            FrameType::Response,
        )
        .await;
    }
    samples.check("addresses.json");
}

#[tokio::test]
async fn mail_source_vectors_state() {
    let registry = first().await;
    let rig = served(&registry, vec![sample("a", 1, 10)], NOW);
    let mut samples = Samples::default();
    let request = json!({"assignment_id": ONE, "revision": "2"});
    rig.wait_ready().await;
    let ready = capture(
        &mut samples,
        &rig,
        "ready",
        DESKTOP,
        STATE,
        request.clone(),
        FrameType::Response,
    )
    .await;
    // The scripted check should use the minimum interval, not a measured delay.
    assert_eq!(ready["result"]["next_check_ms"], NOW + 60_000);

    // A prior position with no saved progress creates a gap without drawing a batch.
    rig.batch(json!("lost-position")).await;
    capture(
        &mut samples,
        &rig,
        "gap",
        DESKTOP,
        STATE,
        request.clone(),
        FrameType::Response,
    )
    .await;

    rig.trial.change(|mail| mail.process = 0);
    rig.batch(Json::Null).await;
    capture(
        &mut samples,
        &rig,
        "mail-closed-with-gap",
        DESKTOP,
        STATE,
        request,
        FrameType::Response,
    )
    .await;
    capture(
        &mut samples,
        &rig,
        "assignment-not-current",
        DESKTOP,
        STATE,
        json!({"assignment_id": ONE, "revision": "1"}),
        FrameType::Response,
    )
    .await;
    samples.check("state.json");
}

#[tokio::test]
async fn mail_source_vectors_refusals() {
    let registry = first().await;
    let rig = served(&registry, vec![], NOW);
    let mut samples = Samples::default();
    for (channel, module, caller, methods) in [
        (
            BOUND_REGISTRY,
            "entorhinal",
            "registry",
            [BATCH, STATE, WATCH, GAP],
        ),
        (
            BOUND_BASAL,
            "basal",
            "automations",
            [ADDRESSES, STATE, WATCH, GAP],
        ),
    ] {
        assert_eq!(
            knock(&rig, channel, module, management()).await.header.ty,
            FrameType::Response
        );
        // Other management requests reach handle_route_request instead of the
        // Mail dispatcher. They must be refused there, too.
        capture(
            &mut samples,
            &rig,
            &format!("{caller}-cannot-list-abilities"),
            channel,
            "ability_access.list",
            json!({"agent_id": A}),
            FrameType::Error,
        )
        .await;
        for method in methods {
            capture(
                &mut samples,
                &rig,
                &format!("{caller}-cannot-call-{method}"),
                channel,
                method,
                mail_params(method),
                FrameType::Response,
            )
            .await;
        }
    }
    capture(
        &mut samples,
        &rig,
        "desktop-cannot-draw",
        DESKTOP,
        BATCH,
        mail_params(BATCH),
        FrameType::Response,
    )
    .await;
    samples.check("refusals.json");
}

fn mail_params(method: &str) -> Json {
    match method {
        BATCH => draw(ONE, 2, Json::Null),
        STATE => json!({"assignment_id": ONE, "revision": "2"}),
        GAP => json!({"assignment_id": ONE, "expected_revision": "2", "gap_id": "previous-gap"}),
        _ => json!({}),
    }
}

async fn batch(samples: &mut Samples, rig: &Rig, case: &str, params: Json) -> Json {
    capture(
        samples,
        rig,
        case,
        BASAL,
        BATCH,
        params,
        FrameType::Response,
    )
    .await
}

fn first_draw() -> Json {
    draw(ONE, 2, Json::Null)
}

#[tokio::test]
async fn mail_source_vectors_batches() {
    let mut samples = Samples::default();
    same_revision_batches(&mut samples).await;
    edited_batches(&mut samples, "accepted").await;
    edited_batches(&mut samples, "discard").await;
    unavailable_batches(&mut samples).await;
    samples.check("batches.json");
}

async fn same_revision_batches(samples: &mut Samples) {
    let registry = first().await;
    let rig = served(&registry, vec![sample("a", 1, 10), sample("a", 2, 11)], NOW);
    let first = batch(samples, &rig, "frozen-batch", first_draw()).await;
    batch(samples, &rig, "frozen-batch-repeated", first_draw()).await;

    // Filing one message away changes the frozen batch without losing the position.
    rig.trial
        .change(|mail| mail.letters.retain(|letter| letter.number == 2));
    rig.now.store(13_000, Ordering::Release);
    batch(samples, &rig, "batch-changed", first_draw()).await;
    let mut discard = first_draw();
    discard["discard_batch_ref"] = first["result"]["batch_ref"].clone();
    let replacement = batch(samples, &rig, "discard-changed-batch", discard.clone()).await;
    batch(samples, &rig, "discard-repeated", discard).await;
    let accepted = draw(ONE, 2, replacement["result"]["position"].clone());
    batch(samples, &rig, "nothing-after-accepting", accepted.clone()).await;
    batch(samples, &rig, "accepted-position-repeated", accepted).await;

    batch(
        samples,
        &rig,
        "position-lost",
        draw(ONE, 2, json!("lost-position")),
    )
    .await;
}

async fn edited_batches(samples: &mut Samples, disposition: &str) {
    let registry = first().await;
    let rig = served(&registry, vec![sample("a", 1, 10), sample("a", 2, 13)], NOW);
    let old = batch(
        samples,
        &rig,
        &format!("before-edit-{disposition}"),
        first_draw(),
    )
    .await;
    let mut edited = row(A, ONE, "a", ADDRESS, 3);
    edited["effective_ms"] = json!(12_500);
    edited["history"] = json!([
        {"revision":"2", "effective_ms":1700, "until_ms":12_500, "rule":{"all_new":true}}
    ]);
    rig.now.store(14_000, Ordering::Release);
    registry.replace(2, &[(A, 1, true)], &[(A, reply(2, edited))]);

    let mut settle = draw(ONE, 3, Json::Null);
    batch(
        samples,
        &rig,
        &format!("unsettled-earlier-batch-{disposition}"),
        settle.clone(),
    )
    .await;
    settle["settle_previous"] = json!({
        "revision":"2", "position": old["result"]["position"],
        "batch_ref": old["result"]["batch_ref"], "disposition": disposition
    });
    if disposition == "discard" {
        batch(samples, &rig, "settle-discarded", settle.clone()).await;
        batch(samples, &rig, "settle-discarded-repeated", settle).await;
        return;
    }

    let mut wrong = settle.clone();
    wrong["settle_previous"]["position"] = json!("wrong-position");
    batch(samples, &rig, "different-earlier-tuple", wrong.clone()).await;

    // Drop the reply after the commit, then retry the same request on a new connection.
    let (saved, continue_reply) = rig.after_save.hold();
    let (writer, mut reader) = rig.start(frame(BASAL, 1, BATCH, settle.clone())).await;
    timeout(crate::test_support::HANG_GUARD, saved)
        .await
        .unwrap()
        .unwrap();
    rig.planes.mail_source.close();
    let _ = continue_reply.send(());
    drop(writer);
    assert!(timeout(crate::test_support::HANG_GUARD, reader.recv())
        .await
        .unwrap()
        .is_none());
    let rig = served(
        &registry,
        vec![sample("a", 1, 10), sample("a", 2, 13)],
        14_000,
    );
    batch(
        samples,
        &rig,
        "settle-accepted-after-lost-reply",
        settle.clone(),
    )
    .await;
    batch(samples, &rig, "settle-accepted-repeated", settle.clone()).await;
    batch(samples, &rig, "settlement-refused", wrong).await;

    std::fs::remove_file(progress_path(&registry, ONE)).unwrap();
    batch(samples, &rig, "settlement-history-lost", settle.clone()).await;
    rig.trial.change(|mail| mail.process = 0);
    batch(
        samples,
        &rig,
        "settlement-history-lost-with-mail-closed",
        settle.clone(),
    )
    .await;

    settle["accepted_position"] = json!("wrong-position");
    batch(samples, &rig, "invalid-settlement", settle).await;
}

async fn unavailable_batches(samples: &mut Samples) {
    let registry = first().await;
    let rig = served(&registry, vec![], NOW);
    rig.wait_ready().await;
    batch(samples, &rig, "nothing-at-first-position", first_draw()).await;
    batch(
        samples,
        &rig,
        "assignment-not-current",
        draw(ONE, 1, Json::Null),
    )
    .await;
    for case in [
        "mail-closed",
        "permission-missing",
        "sign-in-needed",
        "clock-wrong",
        "unknown",
    ] {
        match case {
            "mail-closed" => rig.trial.change(|mail| mail.process = 0),
            "permission-missing" => rig.trial.change(|mail| {
                mail.process = 1;
                mail.permission = Some(State::NotAskedYet);
            }),
            "sign-in-needed" => rig.trial.change(|mail| {
                mail.permission = Some(State::Ready);
                mail.assigned_accounts[0].enabled = Property::Value(false);
            }),
            "clock-wrong" => rig.now.store(1_000, Ordering::Release),
            "unknown" => rig.planes.mail_source.close(),
            _ => unreachable!(),
        }
        batch(samples, &rig, case, first_draw()).await;
    }

    for (case, residence, persist) in [
        ("fonso-elsewhere", "elsewhere", true),
        ("pending", "here", false),
    ] {
        let registry = Registry::with_authority(
            &[(A, 1, true)],
            &[(
                A,
                Registry::reply(1, 1, residence, 1, vec![row(A, ONE, "a", ADDRESS, 2)]),
            )],
            persist,
            Some(Registry::MACHINE),
        )
        .await;
        let rig = served(&registry, vec![], NOW);
        batch(samples, &rig, case, first_draw()).await;
    }
}
