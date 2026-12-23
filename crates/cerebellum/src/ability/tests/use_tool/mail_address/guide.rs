//! The example in the Fonso's guide, followed step by step.

use super::*;

/// What the guide shows. The test below makes the same calls in the same order,
/// so change both together.
const EXAMPLE: &str = r#"let cursor;
do {
  const page = await tools.mail_address.messages_list(cursor ? { cursor } : {});
  if (page.items.length) {
    const { item } = await tools.mail_address.messages_get({ id: page.items[0].id });
    return item.body;
  }
  cursor = page.next_cursor;
} while (cursor !== undefined);
return "No matching mail.";
"#;

/// The operation a program calls by this name, sent as codemode sends it.
async fn from_program(rig: &Rig, name: &str, input: Value) -> Value {
    let action = ["messages.list", "messages.get"]
        .into_iter()
        .find(|action| codemode_operation_name(action) == name)
        .unwrap();
    let (ty, reply) = rig
        .f
        .call(CHANNEL + 1, MAIL_ADDRESS, action, input, None)
        .await;
    assert_eq!(ty, FrameType::Response, "{reply}");
    reply["result"].clone()
}

#[tokio::test]
async fn a_program_that_follows_the_example_reads_a_mail_behind_an_empty_page() {
    let guide = crate::ability::host_builtin(MAIL_ADDRESS).unwrap().guide;
    let example = guide.split("```js\n").nth(1).unwrap();
    assert_eq!(example.split("```").next(), Some(EXAMPLE));

    let Some(rig) = Rig::new() else { return };
    // As many newer mails for somebody else as one call looks at.
    let mut inbox: Vec<_> = (101..=1_100)
        .map(|number| message(number, NEW_ADDRESS))
        .collect();
    assert_eq!(inbox.len(), crate::mail_address::SCAN_LIMIT);
    inbox.extend([message(1, ADDRESS), message(2, ADDRESS)]);
    rig.mail.replace(inbox);
    let head = head_stamp();
    bind_tool(&rig.f, CHANNEL, "thalamus-harness", head, CallMode::Classic).await;
    let run = linked_run_stamp();
    bind_tool(&rig.f, CHANNEL + 1, "basal", run, CallMode::Codemode).await;

    let mut pages = Vec::new();
    let mut input = json!({});
    let item = loop {
        let page = from_program(&rig, "messages_list", input).await;
        let items = page["items"].as_array().unwrap();
        pages.push(items.len());
        if let Some(first) = items.first() {
            let input = json!({"id": first["id"]});
            break from_program(&rig, "messages_get", input).await["item"].take();
        }
        input = json!({"cursor": page["next_cursor"].as_str().expect("the list goes on")});
    };
    assert_eq!(pages, [0, 2]);
    assert_eq!(item["subject"], "Fictional subject 2");
    assert_eq!(item["body"], "Fictional text.");
}
