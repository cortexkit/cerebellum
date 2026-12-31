//! What pressing the only submit button of a form sends, and where to.
//!
//! The approval of a saved login can stand in for the question about pressing
//! that form's button, and then nobody looks at the press any more. So this
//! reads the form more strictly than the ordinary classification does: whatever
//! Chrome could understand in another way than this code gives no answer, and
//! without an answer the person is asked.

use std::collections::BTreeMap;

use super::*;
use cerebellum_permissions::classification::{FormEncoding, FormField, FormPress};

/// Longer names and ids aren't worth reading. A form with one gets no answer.
const MAX_NAME_BYTES: usize = 1024;

impl DomClassificationContext<'_> {
    pub(super) fn form_press(&self, record: &NonTypeClassificationRecord) -> Option<FormPress> {
        // Only a form that sends a login can be covered by the login's approval.
        let submits = record.activation_invokes_form_submit;
        if !(submits && record.credential || record.target_password) {
            return None;
        }
        let target = *self.by_backend_id.get(&record.activation_backend_node_id)?;
        let form = self.form_owner(target)?;
        let controls = self.indexes.controls_by_form.get(&form)?;
        // "Create account" can stand beside "Sign in" in one form.
        let mut submitters = controls.iter().filter(|&&index| self.is_submitter(index));
        let button = *submitters.next()?;
        if submitters.next().is_some() || submits && button != target {
            return None;
        }
        if !controls
            .iter()
            .all(|&index| self.plainly_in_form(index, form) && !self.may_take_payment(index))
        {
            return None;
        }
        Some(FormPress {
            method: self.submit_method(Some(button), form),
            destination_origin: self.plain_destination(button, form)?,
            address: [(button, "formaction"), (form, "action")]
                .into_iter()
                .map(|(index, name)| self.nodes[index].attributes.get(name).cloned())
                .chain(self.indexes.base_hrefs.iter().cloned().map(Some))
                .collect(),
            target: self.submit_target(button, form),
            encoding: self.submit_encoding(button, form),
            button: self.nodes[button].backend_node_id,
            fields: self.fields(controls),
            holds_frame: self.indexes.forms_with_frame.contains(&form),
        })
    }

    /// The controls that hold something the form sends. Other buttons are left
    /// out, because a page may add one that shows the password.
    fn fields(&self, controls: &[usize]) -> BTreeMap<u64, FormField> {
        controls
            .iter()
            .map(|&index| &self.nodes[index])
            .filter(|node| match node.local_name.as_str() {
                "select" | "textarea" => true,
                "input" => !node.attributes.get("type").is_some_and(|kind| {
                    ["button", "reset", "submit", "image"]
                        .iter()
                        .any(|button| kind.eq_ignore_ascii_case(button))
                }),
                _ => false,
            })
            .map(|node| {
                let hidden = node.local_name == "input"
                    && node
                        .attributes
                        .get("type")
                        .is_some_and(|kind| kind.eq_ignore_ascii_case("hidden"));
                let name = node.attributes.get("name").cloned().unwrap_or_default();
                (node.backend_node_id, FormField { hidden, name })
            })
            .collect()
    }

    /// An attribute of the button goes before the form's own.
    fn submit_attribute(&self, button: (usize, &str), form: (usize, &str)) -> Option<&str> {
        [button, form]
            .into_iter()
            .find_map(|(index, name)| self.nodes[index].attributes.get(name))
            .map(String::as_str)
    }

    fn submit_target(&self, button: usize, form: usize) -> Vec<String> {
        let own = self.submit_attribute((button, "formtarget"), (form, "target"));
        if let Some(own) = own.filter(|own| !own.is_empty()) {
            return vec![plain_target(own)];
        }
        // Chrome turns to `<base>` for a form that names nothing.
        let mut shared: Vec<_> = self
            .indexes
            .base_targets
            .iter()
            .filter(|target| !target.is_empty())
            .map(|target| plain_target(target))
            .collect();
        if shared.is_empty() {
            shared.push("_self".to_owned());
        }
        shared
    }

    fn submit_encoding(&self, button: usize, form: usize) -> FormEncoding {
        let declared = self.submit_attribute((button, "formenctype"), (form, "enctype"));
        match declared.map(str::to_ascii_lowercase).as_deref() {
            Some("multipart/form-data") => FormEncoding::Multipart,
            Some("text/plain") => FormEncoding::PlainText,
            // Chrome takes everything else for the default.
            _ => FormEncoding::UrlEncoded,
        }
    }

    /// The forms that input into an element can reach. `path` is the element
    /// and everything around it, `activated` the control that a click on it
    /// passes on to. `None` when it can't be told.
    pub(super) fn input_forms(&self, path: &[usize], activated: u64) -> Option<Vec<String>> {
        // A click on such an element can land on a form inside it.
        if self.indexes.holds_form[*path.first()?] {
            return None;
        }
        let activated = *self.by_backend_id.get(&activated)?;
        let mut forms = Vec::new();
        for &index in path.iter().chain([&activated]) {
            let form = if self.nodes[index].local_name == "form" {
                index
            } else if let Some(owner) = self.form_owner(index) {
                if self.nodes[index].attributes.contains_key("form")
                    && !self.plainly_in_form(index, owner)
                {
                    return None;
                }
                owner
            } else {
                continue;
            };
            forms.push(self.identity(form).identity().ok()?);
        }
        forms.sort_unstable();
        forms.dedup();
        Some(forms)
    }

    /// Whether Chrome can't have given the control another form than ours: it
    /// looks up a `form` attribute by the first element with that id, and never
    /// looks past a shadow root.
    fn plainly_in_form(&self, control: usize, form: usize) -> bool {
        if let Some(id) = self.nodes[control].attributes.get("form") {
            let order = &self.indexes.document_order;
            return !self.indexes.ambiguous_form_ids.contains(id)
                && order[control].is_some()
                && order[form].is_some();
        }
        let mut current = control;
        // The bound ends the walk when a broken capture has a parent cycle.
        for _ in 0..self.by_node_id.len() {
            let parent = self.nodes[current]
                .parent_id
                .and_then(|parent| self.by_node_id.get(&parent));
            match parent {
                Some(&parent) if parent == form => return true,
                Some(&parent) if self.nodes[parent].local_name != "#document-fragment" => {
                    current = parent;
                }
                _ => return false,
            }
        }
        false
    }

    /// The classification knows a payment field by its `autocomplete` only.
    fn may_take_payment(&self, control: usize) -> bool {
        ["name", "id"].iter().any(|attribute| {
            self.nodes[control]
                .attributes
                .get(*attribute)
                .is_some_and(|name| {
                    name.len() > MAX_NAME_BYTES || classification::names_payment(name)
                })
        })
    }

    fn plain_destination(&self, button: usize, form: usize) -> Option<String> {
        let own = classification::canonical_origin(self.current_origin)?;
        let declared = self.nodes[button]
            .attributes
            .get("formaction")
            .or_else(|| self.nodes[form].attributes.get("action"))
            .map_or("", String::as_str);
        // Without an address the form goes to the page itself, whatever its base.
        if declared.is_empty() {
            return Some(own);
        }
        match plain_reference(declared, &own)? {
            Reference::Site(origin) => Some(origin),
            Reference::Path => self
                .indexes
                .base_hrefs
                .iter()
                .all(|base| match plain_reference(base, &own) {
                    Some(Reference::Site(origin)) => origin == own,
                    Some(Reference::Path) => true,
                    None => false,
                })
                .then_some(own),
        }
    }
}

/// Chrome reads words such as `_blank` in any case, and the name of a window or
/// frame exactly.
fn plain_target(target: &str) -> String {
    if target.starts_with('_') {
        target.to_ascii_lowercase()
    } else {
        target.to_owned()
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Reference {
    /// An address that names its site.
    Site(String),
    /// One that stays on the site of its base.
    Path,
}

/// Read an address only if every browser reads it the same way. Chrome takes a
/// backslash for a slash and drops tabs and line breaks, so `/\evil.example`
/// names another site although it looks like a path.
fn plain_reference(address: &str, own: &str) -> Option<Reference> {
    if address
        .chars()
        .any(|ch| ch.is_whitespace() || ch.is_control() || ch == '\\')
    {
        return None;
    }
    let first = address.split(['/', '?', '#']).next().unwrap_or_default();
    let absolute = if address.starts_with("//") {
        let (scheme, _) = own.split_once(':')?;
        format!("{scheme}:{address}")
    } else if first.contains(':') {
        address.to_owned()
    } else {
        return Some(Reference::Path);
    };
    let (scheme, rest) = absolute.split_once("://")?;
    let host = rest.split(['/', '?', '#']).next()?;
    if !matches!(scheme.to_ascii_lowercase().as_str(), "http" | "https")
        || host.is_empty()
        || host.contains('@')
    {
        return None;
    }
    classification::canonical_origin_from_url(&absolute).map(Reference::Site)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::classification::FormMethod;
    use serde_json::json;

    const OWN: &str = "https://login.example";

    /// A sign-in form with one button, whose attributes the tests change.
    fn page(form: &[&str], button: &[&str], more: Vec<Value>) -> Value {
        let mut nodes = vec![
            json!({"nodeId":1,"backendNodeId":1,"nodeType":9,"localName":"#document"}),
            json!({"nodeId":2,"backendNodeId":2,"parentId":1,"nodeType":1,"localName":"form","attributes":form}),
            json!({"nodeId":3,"backendNodeId":3,"parentId":2,"nodeType":1,"localName":"input","attributes":["type","email"]}),
            json!({"nodeId":4,"backendNodeId":4,"parentId":2,"nodeType":1,"localName":"input","attributes":["type","password"]}),
            json!({"nodeId":5,"backendNodeId":5,"parentId":2,"nodeType":1,"localName":"button","attributes":button}),
        ];
        nodes.extend(more);
        json!({ "nodes": nodes })
    }

    fn press(dom: &Value) -> Option<FormPress> {
        press_of(dom, 5)
    }

    fn press_of(dom: &Value, button: u64) -> Option<FormPress> {
        classify_flattened_document(
            dom.as_object().unwrap(),
            &BackendNodeIdentity::new("target", "frame", button).unwrap(),
            1,
            OWN,
        )
        .unwrap()
        .form_press
    }

    fn destination(action: &str, bases: &[&str]) -> Option<String> {
        let bases = (50u64..)
            .zip(bases)
            .map(|(id, href)| {
                json!({"nodeId":id,"backendNodeId":id,"parentId":1,"nodeType":1,"localName":"base","attributes":["href",href]})
            })
            .collect();
        press(&page(&["method", "post", "action", action], &[], bases))
            .map(|press| press.destination_origin)
    }

    #[test]
    fn a_plain_form_names_its_method_and_site() {
        let sent = |form: &[&str], button: &[&str]| {
            let press = press(&page(form, button, vec![])).unwrap();
            assert_eq!(press.destination_origin, OWN);
            press.method
        };
        assert_eq!(sent(&["method", "POST"], &[]), FormMethod::Post);
        assert_eq!(sent(&[], &[]), FormMethod::Get);
        assert_eq!(
            sent(&["method", "post"], &["formmethod", "get"]),
            FormMethod::Get
        );
        assert_eq!(
            press(&page(
                &["method", "post", "action", "/session"],
                &["formaction", "https://other.example/in"],
                vec![]
            ))
            .unwrap()
            .destination_origin,
            "https://other.example"
        );
    }

    #[test]
    fn an_address_that_chrome_could_read_as_another_site_gives_no_destination() {
        for action in [
            "",
            "/session",
            "session",
            "?next=a:b",
            "https://login.example/in",
            "//login.example/in",
        ] {
            assert_eq!(destination(action, &[]).as_deref(), Some(OWN), "{action:?}");
        }
        assert_eq!(
            destination("https://evil.example", &[]).as_deref(),
            Some("https://evil.example")
        );
        for action in [
            "\\\\evil.example",
            "/\\evil.example",
            "/\t/evil.example",
            "/\n/evil.example",
            " https://login.example",
            "https:/evil.example",
            "https:///evil.example",
            "https://login.example@evil.example/",
        ] {
            assert_eq!(
                classified_press(&["method", "post", "action", action]),
                None,
                "{action:?}"
            );
        }
    }

    /// Some of these addresses already keep the form from being classified.
    fn classified_press(form: &[&str]) -> Option<FormPress> {
        classify_flattened_document(
            page(form, &[], vec![]).as_object().unwrap(),
            &BackendNodeIdentity::new("target", "frame", 5).unwrap(),
            1,
            OWN,
        )
        .ok()?
        .form_press
    }

    #[test]
    fn a_base_address_counts_only_if_every_one_stays_on_the_site() {
        for bases in [&["/app/"][..], &["https://login.example/app/"]] {
            assert_eq!(destination("session", bases).as_deref(), Some(OWN));
        }
        for bases in [
            &["https://evil.example/"][..],
            &["https:/evil.example/"],
            &["\\\\evil.example"],
            &["/app/", "https://evil.example/"],
        ] {
            assert_eq!(destination("session", bases), None, "{bases:?}");
        }
        assert_eq!(
            destination("", &["https://evil.example/"]).as_deref(),
            Some(OWN),
            "a form without an address goes to its page"
        );
    }

    #[test]
    fn a_second_submit_button_or_a_payment_name_gives_no_answer() {
        let beside = |tag: &str, attributes: &[&str]| {
            press(&page(
                &["method", "post"],
                &[],
                vec![
                    json!({"nodeId":6,"backendNodeId":6,"parentId":2,"nodeType":1,"localName":tag,"attributes":attributes}),
                ],
            ))
        };
        assert!(beside("button", &["type", "button"]).is_some());
        assert!(beside("input", &["name", "remember"]).is_some());
        assert!(beside("button", &[]).is_none());
        assert!(beside("input", &["type", "image"]).is_none());
        assert!(beside("input", &["name", "cardNumber"]).is_none());
        assert!(beside("input", &["id", "cvv"]).is_none());
    }

    #[test]
    fn a_button_that_chrome_could_give_another_form_gives_no_answer() {
        let outside = |more: Vec<Value>| {
            let mut dom = page(&["method", "post", "id", "in"], &["form", "in"], more);
            dom["nodes"][4]["parentId"] = json!(1);
            press(&dom)
        };
        assert!(outside(vec![]).is_some());
        for tag in ["form", "div"] {
            assert!(
                outside(vec![json!({"nodeId":6,"backendNodeId":6,"parentId":1,"nodeType":1,"localName":tag,"attributes":["id","in"]})])
                    .is_none(),
                "a second element with the form's id: {tag}"
            );
        }

        let mut dom = page(
            &["method", "post"],
            &[],
            vec![
                json!({"nodeId":6,"backendNodeId":6,"parentId":2,"nodeType":1,"localName":"div","attributes":[],"shadowRoots":[{"nodeId":7}]}),
                json!({"nodeId":7,"backendNodeId":7,"nodeType":11,"localName":"#document-fragment"}),
            ],
        );
        assert!(press(&dom).is_some());
        dom["nodes"][4]["parentId"] = json!(7);
        assert!(press(&dom).is_none(), "a button in a shadow root");
    }

    /// The password field and the button describe the same form, and any change
    /// of what the form sends or of where to makes the two differ.
    #[test]
    fn a_changed_form_is_no_longer_the_one_of_its_password_field() {
        const FORM: &[&str] = &["method", "post", "action", "/in"];
        let input = |attributes: &[&str]| json!({"nodeId":6,"backendNodeId":6,"parentId":2,"nodeType":1,"localName":"input","attributes":attributes});
        let filled = press_of(&page(FORM, &[], vec![]), 4);
        assert!(filled.is_some());
        assert_eq!(filled, press(&page(FORM, &[], vec![])));
        assert_eq!(
            filled,
            press(&page(FORM, &[], vec![input(&["type", "button"])])),
            "a button that sends nothing"
        );
        let base = json!({"nodeId":6,"backendNodeId":6,"parentId":1,"nodeType":1,"localName":"base","attributes":["href","/app/"]});
        let frame = json!({"nodeId":6,"backendNodeId":6,"parentId":2,"nodeType":1,"localName":"iframe","attributes":[]});
        for changed in [
            page(&["method", "post", "action", "/out"], &[], vec![]),
            page(&["action", "/in"], &[], vec![]),
            page(FORM, &["formaction", "/out"], vec![]),
            page(FORM, &[], vec![input(&["type", "hidden"])]),
            page(FORM, &[], vec![base]),
            page(FORM, &[], vec![frame]),
        ] {
            assert_ne!(filled, press(&changed), "{changed}");
        }
        let mut other_button = page(FORM, &[], vec![]);
        other_button["nodes"][4]["backendNodeId"] = json!(9);
        assert_ne!(filled, press_of(&other_button, 9));
    }

    #[test]
    fn only_new_hidden_inputs_can_be_added_after_the_login_fill() {
        const FORM: &[&str] = &["method", "post"];
        let input = |id: u64, attributes: &[&str]| json!({"nodeId":id,"backendNodeId":id,"parentId":2,"nodeType":1,"localName":"input","attributes":attributes});
        let original = || input(6, &["type", "hidden"]);
        let filled = press_of(&page(FORM, &[], vec![original()]), 4).unwrap();
        let after = |more| press(&page(FORM, &[], more)).unwrap();

        assert!(filled.matches_after_fill(&after(vec![original(), input(7, &["type", "HiDdEn"])])));
        assert!(!filled.matches_after_fill(&after(vec![input(7, &["type", "hidden"])])));
        assert!(!filled.matches_after_fill(&after(vec![original(), input(7, &[])])));
        assert!(!filled.matches_after_fill(&after(vec![original(), input(7, &["hidden", ""])])));
        assert!(!filled.matches_after_fill(&after(vec![input(6, &["type", "text"])])));
    }

    #[test]
    fn a_form_with_another_window_encoding_or_field_name_is_not_the_filled_one() {
        const FORM: &[&str] = &["method", "post"];
        let with = |more: &[&'static str]| [FORM, more].concat();
        let base = |target| json!({"nodeId":6,"backendNodeId":6,"parentId":1,"nodeType":1,"localName":"base","attributes":["target",target]});
        let same = |one: &Value, other: &Value| {
            press_of(one, 4)
                .unwrap()
                .matches_after_fill(&press(other).unwrap())
        };
        let plain = page(FORM, &[], vec![]);
        for unchanged in [
            page(&with(&["target", "_self"]), &[], vec![]),
            page(&with(&["target", "_SELF"]), &[], vec![]),
            page(&with(&["target", ""]), &[], vec![]),
            page(
                &with(&["target", "other"]),
                &["formtarget", "_self"],
                vec![],
            ),
            page(FORM, &[], vec![base("_self")]),
            page(FORM, &["formtarget", "_self"], vec![base("other")]),
            page(
                &with(&["enctype", "application/x-www-form-urlencoded"]),
                &[],
                vec![],
            ),
            page(&with(&["enctype", "unknown"]), &[], vec![]),
            page(
                &with(&["enctype", "text/plain"]),
                &["formenctype", ""],
                vec![],
            ),
        ] {
            assert!(same(&plain, &unchanged), "{unchanged}");
            assert!(same(&unchanged, &plain), "{unchanged}");
        }
        for changed in [
            page(&with(&["target", "_blank"]), &[], vec![]),
            page(&with(&["target", "other"]), &[], vec![]),
            page(FORM, &["formtarget", "other"], vec![]),
            page(FORM, &[], vec![base("other")]),
            page(&with(&["enctype", "multipart/form-data"]), &[], vec![]),
            page(&with(&["enctype", "TEXT/plain"]), &[], vec![]),
            page(FORM, &["formenctype", "text/plain"], vec![]),
        ] {
            assert!(!same(&plain, &changed), "{changed}");
            assert!(!same(&changed, &plain), "{changed}");
        }

        let named = |id: u64, name: Option<&str>| {
            let mut dom = page(FORM, &[], vec![]);
            let mut attributes = vec!["type", if id == 4 { "password" } else { "email" }];
            attributes.extend(name.into_iter().flat_map(|name| ["name", name]));
            dom["nodes"][id as usize - 1]["attributes"] = json!(attributes);
            dom
        };
        for id in [3, 4] {
            assert!(same(&named(id, None), &named(id, Some(""))));
            assert!(same(&named(id, Some("one")), &named(id, Some("one"))));
            assert!(!same(&named(id, None), &named(id, Some("one"))));
            assert!(!same(&named(id, Some("one")), &named(id, Some("two"))));
        }
    }

    #[test]
    fn a_hidden_field_may_change_its_value_but_not_its_name() {
        let hidden = |name, value| {
            json!({"nodeId":6,"backendNodeId":6,"parentId":2,"nodeType":1,"localName":"input",
                "attributes":["type","hidden","name",name,"value",value]})
        };
        let form = |field| page(&["method", "post"], &[], vec![field]);
        let filled = press_of(&form(hidden("token", "one")), 4).unwrap();
        let after = |field| press(&form(field)).unwrap();
        assert!(filled.matches_after_fill(&after(hidden("token", "two"))));
        assert!(!filled.matches_after_fill(&after(hidden("other", "one"))));
    }

    #[test]
    fn input_reaches_the_forms_around_an_element_and_its_labels_control() {
        let reached = |target: u64, more: Vec<Value>| {
            classify_flattened_document(
                page(&["id", "in"], &[], more).as_object().unwrap(),
                &BackendNodeIdentity::new("target", "frame", target).unwrap(),
                1,
                OWN,
            )
            .unwrap()
            .input_forms
        };
        let node = |id: u64, parent: u64, tag: &str, attributes: &[&str]| json!({"nodeId":id,"backendNodeId":id,"parentId":parent,"nodeType":1,"localName":tag,"attributes":attributes});
        let form = |id: u64| {
            NodeIdentityInput::new("target", "frame", id)
                .identity()
                .unwrap()
        };
        let own = Some(vec![form(2)]);
        assert_eq!(reached(3, vec![]), own);
        assert_eq!(reached(6, vec![node(6, 2, "div", &[])]), own);
        assert_eq!(reached(6, vec![node(6, 1, "input", &["form", "in"])]), own);
        assert_eq!(reached(6, vec![node(6, 1, "button", &[])]), Some(vec![]));
        // A label passes its click on to the control that it names.
        let label = |parent| {
            vec![
                node(6, 1, "label", &["for", "keep"]),
                node(7, parent, "input", &["type", "checkbox", "id", "keep"]),
            ]
        };
        assert_eq!(reached(6, label(2)), own);
        assert_eq!(reached(6, label(1)), Some(vec![]));

        for (case, inside) in [
            ("a form", node(7, 6, "form", &[])),
            ("an embedded page", node(7, 6, "iframe", &[])),
            ("a control of a form", node(7, 6, "input", &["form", "in"])),
        ] {
            let outer = node(6, 1, "div", &[]);
            assert_eq!(reached(6, vec![outer, inside]), None, "{case}");
        }
        assert_eq!(reached(6, vec![node(6, 1, "iframe", &[])]), None);
        let twice = vec![
            node(6, 1, "input", &["form", "in"]),
            node(7, 1, "div", &["id", "in"]),
        ];
        assert_eq!(reached(6, twice), None, "two elements with the form's id");
    }
}
