//! One frame's accessibility nodes by id. A page can have thousands, so going
//! through all of them for each child or name would take millions of comparisons.
//!
//! Chrome can name an id twice in one reply. The first node counts, as it would
//! for a search from the front.

use super::*;

#[cfg(any(test, browser_fixtures))]
thread_local! { static NODE_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }

/// Counted in tests, so that they notice a search through all nodes, not its time.
#[inline(always)]
fn read_node() {
    #[cfg(any(test, browser_fixtures))]
    NODE_READS.with(|reads| reads.set(reads.get() + 1));
}

/// The nodes looked at on this thread since the last call.
#[cfg(any(test, browser_fixtures))]
pub fn take_node_reads() -> usize {
    NODE_READS.with(std::cell::Cell::take)
}

pub(super) struct AxNodes {
    nodes: Vec<RawAxNode>,
    by_id: HashMap<String, usize>,
}

impl AxNodes {
    pub(super) fn parse(values: &[Value]) -> Result<Self, NavigationDriveError> {
        let mut nodes = Vec::with_capacity(values.len());
        let mut by_id = HashMap::with_capacity(values.len());
        for value in values {
            read_node();
            let node = RawAxNode::from_value(value)?;
            by_id.entry(node.node_id.clone()).or_insert(nodes.len());
            nodes.push(node);
        }
        Ok(Self { nodes, by_id })
    }

    pub(super) fn root(&self) -> Option<&RawAxNode> {
        self.nodes.first()
    }

    fn get(&self, id: &str) -> Option<&RawAxNode> {
        read_node();
        self.by_id.get(id).map(|index| &self.nodes[*index])
    }

    /// The declared children in their order, without those the reply lacks.
    pub(super) fn children(&self, id: &str) -> Result<Vec<RawAxNode>, NavigationDriveError> {
        let parent = self.get(id).ok_or(NavigationDriveError::CdpFailure)?;
        Ok(parent
            .child_ids
            .iter()
            .filter_map(|child| self.get(child).cloned())
            .collect())
    }
}

/// The full role and name of the first accessible node of each DOM node.
#[doc(hidden)]
pub struct AxRoleNames<'a>(HashMap<u64, &'a Value>);

impl<'a> AxRoleNames<'a> {
    #[doc(hidden)]
    pub fn new(nodes: &'a [Value]) -> Self {
        let mut by_backend = HashMap::with_capacity(nodes.len());
        for node in nodes {
            read_node();
            if let Some(backend) = node["backendDOMNodeId"].as_u64() {
                if node["ignored"] == false {
                    by_backend.entry(backend).or_insert(node);
                }
            }
        }
        Self(by_backend)
    }

    #[doc(hidden)]
    pub fn get(&self, backend: u64) -> Option<(String, String)> {
        read_node();
        let node = self.0.get(&backend)?;
        Some((
            node.pointer("/role/value")?.as_str()?.into(),
            node.pointer("/name/value")?.as_str()?.into(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn node(id: &str, name: &str, backend: u64, children: &[&str]) -> Value {
        json!({"nodeId":id,"ignored":false,"role":{"value":"button"},"name":{"value":name},
            "backendDOMNodeId":backend,"childIds":children})
    }

    #[test]
    fn the_first_node_of_an_id_counts_and_a_missing_child_is_left_out() {
        let nodes = [
            node("root", "Page", 1, &["a", "gone", "b"]),
            node("a", "First", 10, &["c"]),
            node("a", "Second", 11, &["b"]),
            node("b", "Last", 12, &[]),
            node("c", "Inner", 13, &[]),
            node("root", "Other page", 14, &[]),
        ];
        let observation = snapshot_from_capture(
            &nodes,
            json!({"nodes":[]}).as_object().unwrap(),
            "target",
            "main",
            1,
            "https://example.com/",
            "https://example.com",
        )
        .unwrap();
        let names: Vec<_> = observation
            .records
            .iter()
            .map(|record| (record.depth, record.name.as_str()))
            .collect();
        assert_eq!(
            names,
            [(0, "Page"), (1, "First"), (2, "Inner"), (1, "Last")]
        );
        assert!(observation.ax_truncated, "a declared child is missing");
    }

    #[test]
    fn a_dom_node_is_named_by_its_first_accessible_node_only() {
        let mut ignored = node("a", "Hidden", 10, &[]);
        ignored["ignored"] = json!(true);
        let mut without_role = node("c", "Nameless", 11, &[]);
        without_role.as_object_mut().unwrap().remove("role");
        let nodes = [
            ignored,
            node("b", "Shown", 10, &[]),
            node("b", "Repeated", 10, &[]),
            without_role,
            node("d", "Later", 11, &[]),
        ];
        let names = AxRoleNames::new(&nodes);
        assert_eq!(names.get(10), Some(("button".into(), "Shown".into())));
        assert_eq!(names.get(11), None);
        assert_eq!(names.get(12), None);
    }
}
