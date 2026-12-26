use super::*;
use crate::browser::navigation::ax_index::take_node_reads;

/// The accessibility nodes that one snapshot of a page with `rows` buttons looks at.
async fn node_reads(rows: u64) -> usize {
    let fixture = Fixture::new();
    let ids: Vec<_> = (0..rows).map(|row| format!("row-{row}")).collect();
    let mut nodes = vec![
        json!({"nodeId":"root","ignored":false,"role":{"value":"RootWebArea"},"name":{"value":"Rows"},"backendDOMNodeId":1,"frameId":"main","childIds":ids}),
    ];
    nodes.extend(ids.iter().zip(100_u64..).map(|(id, backend)| {
        json!({"nodeId":id,"ignored":false,"role":{"value":"button"},"name":{"value":id},"backendDOMNodeId":backend})
    }));
    {
        let mut state = fixture.state.lock().unwrap();
        state.top_level_only = true;
        state.ax_override = Some(json!({"nodes":nodes}));
    }
    let tab = fixture.claim(1).await;
    take_node_reads();
    let (reply, _) = fixture.snapshot(1, &tab, "allow_30m").await;
    assert_eq!(reply["outcome"], "ok", "{reply}");
    take_node_reads()
}

#[tokio::test]
async fn a_snapshot_looks_at_each_accessibility_node_a_fixed_number_of_times() {
    let small = node_reads(100).await;
    let large = node_reads(400).await;
    assert!(small >= 100, "the snapshot read no nodes: {small}");
    // Going through all nodes for each child or name would make it sixteen times as many.
    assert!(large <= 5 * small, "{small} reads became {large}");
}
