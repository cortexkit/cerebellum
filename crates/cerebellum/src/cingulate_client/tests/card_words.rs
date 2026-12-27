//! Filing the facts of a card's texts beside the English.

use super::*;
use crate::cingulate_client::features::CingulateFeatures;

const REQUEST: Duration = Duration::from_secs(1_800);

fn body() -> Value {
    crate::login_capture::consent_question(&crate::login_capture::CaptureRequest {
        credential_domain: "shop.example".into(),
        account: "work".into(),
        fetch_url: "https://shop.example/".into(),
        login_url: "https://shop.example/login".into(),
    })
}

fn features(card_words: bool) -> CingulateFeatures {
    CingulateFeatures {
        option_group: true,
        card_words,
        ..Default::default()
    }
}

/// What Cingulate 0.89.0 answered to a card with a text that `words` didn't cover.
fn words_incomplete() -> Reply {
    Reply::ErrorBody(
        br#"{"code":"elicitation_invalid_request","detail":{"reason":"words_incomplete"},"message":"words.facts[1].label does not match the card's texts"}"#
            .to_vec(),
    )
}

/// File the card with these replies, and return what was sent for it.
async fn filed(
    card_words: bool,
    replies: impl IntoIterator<Item = Reply>,
) -> (Vec<Value>, Result<String, Ending>) {
    let peer = ScriptedCingulate::new();
    peer.report_features(Some(features(card_words)));
    for reply in replies {
        peer.then(wire::CONSENT_REQUEST, reply);
    }
    let desk = ConsentDesk::new(Arc::new(peer.clone()));
    let (live, _) = live_call("sc_head_alf");
    let card = request_for(CardKind::LoginCapture, &body(), REQUEST);
    let mut session = desk.session(&live).await.unwrap();
    let raised = session.raise_fixture(card, "login").await;
    let sent = peer.calls().into_iter().map(|(_, params)| params);
    (sent.collect(), raised)
}

#[tokio::test]
async fn a_card_has_its_facts_only_for_a_service_that_takes_them() {
    let (without, raised) = filed(false, [created()]).await;
    assert!(raised.is_ok());
    let (with, raised) = filed(true, [created()]).await;
    assert!(raised.is_ok());
    let [mut with] = <[Value; 1]>::try_from(with).unwrap();
    let words = with.as_object_mut().unwrap().remove("words");
    assert_eq!(words.as_ref(), body().get("words"));
    assert!(words.is_some());
    // As bytes: the facts change nothing else in the request.
    assert_eq!(with.to_string(), without[0].to_string());
}

#[tokio::test]
async fn a_card_with_incomplete_facts_is_filed_once_more_in_english() {
    let (sent, raised) = filed(true, [words_incomplete(), created()]).await;
    assert!(raised.is_ok());
    let [mut first, second] = <[Value; 2]>::try_from(sent).unwrap();
    assert!(first.as_object_mut().unwrap().remove("words").is_some());
    assert_eq!(first.to_string(), second.to_string());

    // The second refusal counts, and so does one that has nothing to do with the facts.
    let (sent, raised) = filed(true, [words_incomplete(), words_incomplete()]).await;
    assert_eq!((sent.len(), raised), (2, Err(Ending::DeliveryFailed)));
    let refused = Reply::Refused("elicitation_invalid_request");
    let (sent, raised) = filed(true, [refused]).await;
    assert_eq!((sent.len(), raised), (1, Err(Ending::DeliveryFailed)));
    let (sent, raised) = filed(false, [words_incomplete()]).await;
    assert_eq!((sent.len(), raised), (1, Err(Ending::DeliveryFailed)));
}

/// An older service gets no choice for the whole computer. The facts must not speak of a
/// choice that isn't on the card.
#[test]
fn the_facts_of_a_choice_go_with_the_choice() {
    let mut body = body();
    let options = body["params"]["options"].as_array_mut().unwrap();
    options[0]["group"] = json!("danger");
    let mut safe = options[0].clone();
    safe["id"] = json!("allow");
    safe.as_object_mut().unwrap().remove("group");
    options[0]["id"] = json!("computer_30m");
    options.insert(0, safe);
    let options = body["words"]["options"].as_object_mut().unwrap();
    let allow = options["allow"].clone();
    options.insert("computer_30m".into(), allow);

    // The family check knows a capture's own choices only, so take an app's card there.
    body["params"]["target"]["kind"] = json!("app");
    body["params"]["scope"] = json!({"app": "com.example.Editor"});
    for option in body["params"]["options"].as_array_mut().unwrap() {
        if option["id"] == "allow" {
            option["id"] = json!("allow_30m");
        }
    }
    let options = body["words"]["options"].as_object_mut().unwrap();
    let allow = options.remove("allow").unwrap();
    options.insert("allow_30m".into(), allow);

    let filed = |option_group| {
        let features = CingulateFeatures {
            option_group,
            ..features(true)
        };
        request_for(CardKind::AppControl, &body, REQUEST).for_features(features)
    };
    for (option_group, ids) in [
        (true, &["allow_30m", "computer_30m", "deny"][..]),
        (false, &["allow_30m", "deny"]),
    ] {
        let card = filed(option_group);
        let mut said: Vec<_> = card.params["words"]["options"]
            .as_object()
            .unwrap()
            .keys()
            .collect();
        said.sort();
        assert_eq!(said, ids);
        assert_eq!(card.params["options"].as_array().unwrap().len(), ids.len());
    }
}
