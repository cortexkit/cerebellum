//! What pressing the only submit button of a form sends, and where to.
//!
//! The approval of a saved login can stand in for the question about pressing
//! that form's button, and then nobody looks at the press any more. So this
//! reads the form more strictly than the ordinary classification does: whatever
//! Chrome could understand in another way than this code gives no answer, and
//! without an answer the person is asked.

use super::*;
use crate::classification::FormPress;

/// Longer names and ids aren't worth reading. A form with one gets no answer.
const MAX_NAME_BYTES: usize = 1024;

impl DomClassificationContext<'_> {
    pub(super) fn form_press(&self, record: &NonTypeClassificationRecord) -> Option<FormPress> {
        // Only a form that sends a login can be covered by the login's approval.
        if !record.activation_invokes_form_submit || !record.credential {
            return None;
        }
        let button = *self.by_backend_id.get(&record.activation_backend_node_id)?;
        let form = self.form_owner(button)?;
        let controls = self.indexes.controls_by_form.get(&form)?;
        // "Create account" can stand beside "Sign in" in one form.
        let mut submitters = controls.iter().filter(|&&index| self.is_submitter(index));
        if submitters.next() != Some(&button) || submitters.next().is_some() {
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
        })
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
        let own = |method| {
            Some(FormPress {
                method,
                destination_origin: OWN.into(),
            })
        };
        assert_eq!(
            press(&page(&["method", "POST"], &[], vec![])),
            own(FormMethod::Post)
        );
        assert_eq!(press(&page(&[], &[], vec![])), own(FormMethod::Get));
        assert_eq!(
            press(&page(&["method", "post"], &["formmethod", "get"], vec![])),
            own(FormMethod::Get)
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
}
