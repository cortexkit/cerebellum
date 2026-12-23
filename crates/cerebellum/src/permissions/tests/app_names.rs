//! The list reads what runs once, not once for each application it shows.

use super::*;

struct OneReading(AtomicU64);
impl management::TargetResolver for OneReading {
    fn resolve(&self, bundle: &str) -> TargetResolution {
        panic!("the list looked up {bundle} alone")
    }
    fn running_names(&self, identities: &BTreeSet<String>) -> Option<BTreeMap<String, String>> {
        self.0.fetch_add(1, Ordering::SeqCst);
        assert_eq!(
            identities.iter().collect::<Vec<_>>(),
            ["com.apple.Preview", "com.apple.TextEdit"]
        );
        Some([("com.apple.TextEdit".into(), "Text\u{202e}Edit".into())].into())
    }
}

#[tokio::test]
async fn one_reading_of_what_runs_names_every_application_in_the_list() {
    let (mut planes, store, _, _) = fixture(corpus_rows());
    let running = Arc::new(OneReading(AtomicU64::new(0)));
    planes.management = Arc::new(
        management::ManagementPlane::new(running.clone()).with_agent_grants(store.clone()),
    );
    let (_, listed) = call(&planes, aggregator(), LIST, json!({})).await;
    let subject = |id: &str| {
        let rows = listed["grants"].as_array().unwrap();
        let row = rows.iter().find(|row| row["id"] == id).unwrap();
        row["subject_label"].as_str().unwrap().to_owned()
    };
    assert_eq!(subject("grt_01"), "TextEdit");
    // It doesn't run, so its identity stays.
    assert_eq!(subject("grt_05"), "com.apple.Preview");
    assert_eq!(running.0.load(Ordering::SeqCst), 1);
}
