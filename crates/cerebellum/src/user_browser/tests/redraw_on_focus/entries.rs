//! Which entry a new button belongs to, by what the page writes on the button
//! and on the elements around it.

use super::*;

/// One entry of a list made of plain boxes, without any list markup.
#[derive(Clone)]
struct Entry {
    text: &'static str,
    outer: Value,
    button: Value,
}

fn draft(id: &str) -> Entry {
    Entry {
        text: "Untitled draft",
        outer: json!(["data-id", id]),
        button: json!(["type", "button"]),
    }
}

/// The page with `entries`, and the position of entry `hit` under the mouse.
fn boxes(generation: u64, entries: &[Entry], hit: usize) -> Page {
    let mut nodes = vec![
        json!({"nodeId":1,"backendNodeId":1,"nodeType":9,"nodeName":"#document","localName":"","nodeValue":""}),
    ];
    let node = |id: u64, parent: u64, tag: &str, attributes: &Value| {
        json!({"nodeId":id,"parentId":parent,"backendNodeId":id,"nodeType":1,
            "nodeName":tag.to_ascii_uppercase(),"localName":tag,"attributes":attributes})
    };
    let text = |id: u64, parent: u64, value: &str| {
        json!({"nodeId":id,"parentId":parent,"backendNodeId":id,"nodeType":3,
            "nodeName":"#text","localName":"","nodeValue":value})
    };
    nodes.push(node(2, 1, "html", &json!([])));
    nodes.push(node(3, 2, "body", &json!([])));
    nodes.push(node(4, 3, "main", &json!([])));
    let mut buttons = Vec::new();
    let id = |index: usize| 1000 * (generation + 1) + 10 * index as u64;
    for (index, entry) in entries.iter().enumerate() {
        let id = id(index);
        nodes.extend([
            node(id, 4, "div", &entry.outer),
            node(id + 1, id, "p", &json!([])),
            text(id + 2, id + 1, entry.text),
            node(id + 3, id, "span", &json!([])),
            node(id + 4, id + 3, "button", &entry.button),
            text(id + 5, id + 4, "Stop"),
        ]);
        buttons.push(
            json!({"nodeId":format!("control-{id}"),"ignored":false,"role":{"value":"button"},
            "name":{"value":"Stop"},"backendDOMNodeId":id + 4}),
        );
    }
    let children: Vec<_> = buttons.iter().map(|node| node["nodeId"].clone()).collect();
    let mut ax = vec![
        json!({"nodeId":"root","ignored":false,"role":{"value":"RootWebArea"},"name":{"value":"Drafts"},
        "backendDOMNodeId":1,"frameId":"main","childIds":children}),
    ];
    ax.extend(buttons);
    Page {
        dom: json!({"nodes":nodes}),
        ax: json!({"nodes":ax}),
        hit: id(hit) + 4,
    }
}

const REFUSED: &str = "while the click was being prepared";

#[tokio::test]
async fn two_drafts_that_changed_places_are_not_confused() {
    let page = Devices::open(|count| {
        let mut drafts = [draft("5"), draft("9")];
        if count > 0 {
            drafts.reverse();
        }
        boxes(count, &drafts, 0)
    })
    .await;
    let reply = page.stop().await;
    page.refused(&reply, REFUSED);
}

#[tokio::test]
async fn entries_that_read_the_same_are_never_chosen_between() {
    // Whatever their attributes say, before the redraw, after it, or both.
    for ids in [["5", "5"], ["5", "9"]] {
        for (before, after) in [(2, 2), (2, 1), (1, 2)] {
            let page = Devices::open(move |count| {
                let drafts = ids.map(draft);
                let shown = if count == 0 { before } else { after };
                boxes(count, &drafts[..shown], 0)
            })
            .await;
            let reply = page.stop().await;
            page.refused(&reply, REFUSED);
        }
    }
}

#[tokio::test]
async fn an_entry_with_other_attributes_is_another_entry() {
    let none = json!([]);
    for (before, after) in [
        (json!(["data-id", "5"]), json!(["data-id", "9"])),
        (json!(["id", "draft-5"]), json!(["id", "draft-9"])),
        (json!(["name", "five"]), json!(["name", "nine"])),
        (json!(["value", "5"]), json!(["value", "9"])),
        (json!(["data-testid", "a"]), json!(["data-testid", "b"])),
        (json!(["data-url", "/5"]), json!(["data-url", "/9"])),
        // An id that a framework makes up again at each redraw.
        (json!(["id", ":r3:"]), json!(["id", ":r7:"])),
        (json!(["data-key", "5"]), none.clone()),
        (none, json!(["data-key", "9"])),
    ] {
        for on_the_button in [true, false] {
            let (before, after) = (before.clone(), after.clone());
            let page = Devices::open(move |count| {
                let mut entry = draft("5");
                let marks = if count == 0 { &before } else { &after };
                if on_the_button {
                    entry.button = marks.clone();
                } else {
                    entry.outer = marks.clone();
                }
                boxes(count, &[entry], 0)
            })
            .await;
            let reply = page.stop().await;
            page.refused(&reply, REFUSED);
        }
    }
}

#[tokio::test]
async fn a_button_whose_looks_changed_on_focus_is_still_the_same() {
    let page = Devices::open(|count| {
        let mut entry = draft("5");
        entry.outer = json!([
            "data-id",
            "5",
            "class",
            if count == 0 { "row" } else { "row active" }
        ]);
        if count > 0 {
            entry.button = json!(["style", "outline:0", "type", "button"]);
        }
        let mut other = draft("9");
        other.text = "Letter";
        boxes(count, &[entry, other], 0)
    })
    .await;
    let reply = page.stop().await;
    assert_eq!(reply["outcome"], "ok", "{reply}");
    assert_eq!(page.pressed(), [2004]);
}

/// GitHub's pages carry many attributes, and a redraw in the browser keeps the
/// ones the server sent.
#[tokio::test]
async fn a_github_row_that_was_redrawn_with_its_attributes_is_clicked() {
    let page = Devices::open(|count| {
        let mut rows = devices();
        rows[0].attributes = json!([
            "id",
            "dialog-show-6f1c2d",
            "type",
            "button",
            "name",
            "button",
            "data-view-component",
            "true",
            "data-show-dialog-id",
            "dialog-6f1c2d",
            "data-hydro-click",
            "{\"event_type\":\"clicks\"}",
            "data-hydro-click-hmac",
            "2b8e",
            "data-action",
            "click:session-row#stop",
            "data-targets",
            "session-row.buttons",
            "data-turbo",
            "false",
            "class",
            if count == 0 {
                "Button"
            } else {
                "Button focus-visible"
            },
        ]);
        table(count, &rows, None)
    })
    .await;
    let reply = page.stop().await;
    assert_eq!(reply["outcome"], "ok", "{reply}");
    assert_eq!(page.pressed(), [2004]);
}
