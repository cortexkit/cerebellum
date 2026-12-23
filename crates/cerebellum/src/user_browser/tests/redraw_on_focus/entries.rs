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

/// A page from nested `[tag, attributes, child…]`, where a child can be a text.
/// Every button is a control, and the `hit`th "Stop" is under the mouse.
fn drawn(generation: u64, body: &[Value], hit: usize) -> Page {
    struct Drawing {
        next: u64,
        nodes: Vec<Value>,
        buttons: Vec<Value>,
        stops: Vec<u64>,
    }
    fn draw(drawing: &mut Drawing, parent: u64, node: &Value) {
        let id = drawing.next;
        drawing.next += 1;
        if let Some(text) = node.as_str() {
            drawing.nodes.push(
                json!({"nodeId":id,"parentId":parent,"backendNodeId":id,"nodeType":3,
                "nodeName":"#text","localName":"","nodeValue":text}),
            );
            return;
        }
        let tag = node[0].as_str().unwrap();
        drawing.nodes.push(
            json!({"nodeId":id,"parentId":parent,"backendNodeId":id,"nodeType":1,
            "nodeName":tag.to_ascii_uppercase(),"localName":tag,"attributes":node[1]}),
        );
        for child in &node.as_array().unwrap()[2..] {
            draw(drawing, id, child);
        }
        if tag == "button" {
            let name = &node[2];
            drawing.buttons.push(
                json!({"nodeId":format!("control-{id}"),"ignored":false,"role":{"value":"button"},
                "name":{"value":name},"backendDOMNodeId":id}),
            );
            if name == "Stop" {
                drawing.stops.push(id);
            }
        }
    }
    let mut drawing = Drawing {
        next: 1000 * (generation + 1),
        nodes: vec![
            json!({"nodeId":1,"backendNodeId":1,"nodeType":9,"nodeName":"#document","localName":"","nodeValue":""}),
            json!({"nodeId":2,"parentId":1,"backendNodeId":2,"nodeType":1,"nodeName":"HTML","localName":"html","attributes":[]}),
            json!({"nodeId":3,"parentId":2,"backendNodeId":3,"nodeType":1,"nodeName":"BODY","localName":"body","attributes":[]}),
        ],
        buttons: Vec::new(),
        stops: Vec::new(),
    };
    for node in body {
        draw(&mut drawing, 3, node);
    }
    let children: Vec<_> = drawing
        .buttons
        .iter()
        .map(|node| node["nodeId"].clone())
        .collect();
    let mut ax = vec![
        json!({"nodeId":"root","ignored":false,"role":{"value":"RootWebArea"},"name":{"value":"Letters"},
        "backendDOMNodeId":1,"frameId":"main","childIds":children}),
    ];
    ax.extend(drawing.buttons);
    Page {
        dom: json!({"nodes":drawing.nodes}),
        ax: json!({"nodes":ax}),
        hit: drawing.stops[hit],
    }
}

/// `main` with these children.
fn main(children: impl IntoIterator<Item = Value>) -> Value {
    let mut main = vec![json!("main"), json!([])];
    main.extend(children);
    Value::Array(main)
}

fn stop() -> Value {
    json!(["button", ["type", "button"], "Stop"])
}

fn hidden(value: &str) -> Value {
    json!([
        "input",
        ["type", "hidden", "name", "letter", "value", value]
    ])
}

/// Press the first "Stop" of a page that shows `before`, and `after` from the
/// moment it gets focus. The mouse is then on its `hit`th "Stop".
async fn redrawn(before: Vec<Value>, after: Vec<Value>, hit: usize) -> (Devices, Value) {
    let page = Devices::open(move |count| {
        if count == 0 {
            drawn(count, &before, 0)
        } else {
            drawn(count, &after, hit)
        }
    })
    .await;
    // Some of these buttons submit a form, which needs an approval of its own.
    let mut args = click(
        &page.tab,
        &page.snapshot,
        &reference(&page.snapshot, "Stop"),
    );
    args["severity"]["tier"] = json!(4);
    let (reply, _) = page.fixture.call(1, args, "allow_30m").await;
    (page, reply)
}

/// Two entries change places while the page gets focus. What tells them apart
/// stands at another spot each time, and never in a marked entry.
#[tokio::test]
async fn two_boxes_that_changed_places_are_not_confused() {
    type Shape = fn(&str, &str, usize) -> Vec<Value>;
    let shapes: [(&str, bool, Shape); 7] = [
        ("a field with the title", true, |title, _, _| {
            vec![json!([
                "div",
                [],
                ["input", ["type", "text", "value", title]],
                stop()
            ])]
        }),
        (
            "a title, and a number in a form",
            true,
            |title, number, _| {
                vec![json!([
                    "div",
                    [],
                    ["h3", [], title],
                    [
                        "form",
                        ["method", "post", "action", "/stop"],
                        hidden(number),
                        stop()
                    ]
                ])]
            },
        ),
        ("only a number in a form", false, |_, number, _| {
            vec![json!([
                "div",
                [],
                ["h3", [], "Letter"],
                [
                    "form",
                    ["method", "post", "action", "/stop"],
                    hidden(number),
                    stop()
                ]
            ])]
        }),
        ("a button that sends the form", true, |title, number, _| {
            vec![json!([
                "div",
                [],
                ["h3", [], title],
                [
                    "form",
                    ["method", "post", "action", "/stop"],
                    hidden(number),
                    ["button", ["type", "submit"], "Stop"]
                ]
            ])]
        }),
        ("a title beside the form", false, |title, number, _| {
            vec![
                json!(["h3", [], title]),
                json!([
                    "form",
                    ["method", "post", "action", "/stop"],
                    hidden(number),
                    stop()
                ]),
            ]
        }),
        (
            "a form that knows only its position",
            false,
            |title, _, position| {
                vec![
                    json!(["h3", [], title]),
                    json!([
                        "form",
                        ["method", "post", "action", "/stop"],
                        hidden(&position.to_string()),
                        stop()
                    ]),
                ]
            },
        ),
        (
            "one button for wide pages and one for narrow ones",
            true,
            |title, _, _| {
                vec![json!([
                    "div",
                    [],
                    ["h3", [], title],
                    ["div", ["class", "wide"], stop()],
                    ["div", ["class", "narrow"], "Menu", stop()]
                ])]
            },
        ),
    ];
    for (name, readable, shape) in shapes {
        let letters = [("Letter to Anna", "5"), ("Letter to Ben", "9")];
        let page = |letters: &[(&str, &str)]| {
            vec![main(letters.iter().enumerate().flat_map(
                |(position, (title, number))| shape(title, number, position),
            ))]
        };
        let (devices, reply) = redrawn(page(&letters), page(&[letters[1], letters[0]]), 0).await;
        assert_eq!(reply["outcome"], "refused", "{name}: {reply}");
        devices.refused(&reply, REFUSED);
        // The same with one entry, which becomes another one.
        let (devices, reply) = redrawn(page(&letters[..1]), page(&letters[1..]), 0).await;
        assert_eq!(reply["outcome"], "refused", "{name}: {reply}");
        devices.refused(&reply, REFUSED);
        // If the page only draws the same again, the button is pressed, unless
        // the two boxes around the buttons read the same to a person.
        let (_, reply) = redrawn(page(&letters), page(&letters), 0).await;
        let outcome = if readable { "ok" } else { "refused" };
        assert_eq!(reply["outcome"], outcome, "{name}: {reply}");
    }
}

/// A marked entry, of which only the parts a page hides say which one it is, or
/// that stands beside what says it.
#[tokio::test]
async fn a_marked_entry_is_only_the_same_with_all_that_belongs_to_it() {
    static MADE_UP: AtomicU64 = AtomicU64::new(1);
    let record = |title: &str| {
        vec![main([
            json!(["h2", [], title]),
            json!([
                "ul",
                [],
                ["li", [], ["button", ["type", "button"], "Edit"], stop()]
            ]),
        ])]
    };
    let field = |title: &str, number: &str| {
        // The page makes this id up again at each redraw.
        let id = format!(":r{}:", MADE_UP.fetch_add(1, Ordering::Relaxed));
        let title = json!(["input", ["type", "text", "id", id, "value", title]]);
        json!(["li", [], title, hidden(number), stop()])
    };
    let list = |letters: Vec<Value>| {
        let mut list = vec![json!("ul"), json!([])];
        list.extend(letters);
        vec![main([Value::Array(list)])]
    };
    let script = |call: &str| {
        list(vec![json!([
            "li",
            [],
            "Letter",
            ["button", ["type", "button", "onclick", call], "Stop"]
        ])])
    };
    let team = |title: &str| {
        json!([
            "section",
            [],
            ["h2", [], title],
            ["ul", [], ["li", [], "Anna", stop()]]
        ])
    };
    // The button is for the letters that are ticked.
    let chosen = |title: &str| {
        let mut letters = vec![stop()];
        letters.extend(["Letter to Anna", "Letter to Ben"].map(|letter| {
            let ticked = if letter == title {
                json!(["type", "checkbox", "checked", ""])
            } else {
                json!(["type", "checkbox"])
            };
            json!(["p", [], ["input", ticked], letter])
        }));
        vec![main(letters)]
    };
    for (before, after) in [
        (chosen("Letter to Anna"), chosen("Letter to Ben")),
        // A row of buttons that stands in a list of its own.
        (record("Letter to Anna"), record("Letter to Ben")),
        (
            list(vec![field("Letter", "5")]),
            list(vec![field("Letter", "9")]),
        ),
        (script("stop(5)"), script("stop(9)")),
        // The same person in two teams.
        (
            vec![main([team("Red"), team("Blue")])],
            vec![main([team("Blue"), team("Red")])],
        ),
        (vec![main([team("Red")])], vec![main([team("Blue")])]),
    ] {
        let (page, reply) = redrawn(before, after, 0).await;
        page.refused(&reply, REFUSED);
    }
    // An entry that moved is found by what it holds. Other entries and the rest
    // of the page outside its main part may say something else now.
    let anna = || field("Letter to Anna", "5");
    let aside = |text: &str| json!(["aside", [], text]);
    let mut before = list(vec![anna(), field("Letter to Ben", "9")]);
    before.push(aside("3 minutes ago"));
    let mut after = list(vec![field("Letter to Cleo", "11"), anna()]);
    after.push(aside("4 minutes ago"));
    let (page, reply) = redrawn(before, after, 1).await;
    assert_eq!(reply["outcome"], "ok", "{reply}");
    assert_eq!(page.pressed().len(), 1, "{reply}");
}
