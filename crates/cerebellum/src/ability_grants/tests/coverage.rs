use super::*;

const CALENDAR: &str = "cap/calendar.read@1";
const MAIL: &str = "cap/mail.read@1";

fn installed_reach() -> Reach {
    serde_json::from_value(json!({
        "apps": [
            row_json()["reach"]["apps"][0],
            {"title": "Reader", "linux": {"desktop_id": "reader.desktop"}}
        ],
        "sites": ["https://example.com", "https://elsewhere.test"],
        "stores": [CALENDAR, MAIL]
    }))
    .unwrap()
}

fn grant(home: &DataHome) -> GrantRow {
    let store = home.store(Some(MACHINE));
    store.enable_unrestricted_mail_fixture(AGENT);
    let mut granted = row();
    granted.reach = installed_reach();
    granted.picks.sites = vec!["https://example.com".into()];
    granted.picks.stores = [(CALENDAR.into(), vec!["gone".into(), "fresh".into()])].into();
    save(&store, granted);
    snapshot(&store).row.unwrap()
}

#[test]
fn the_unchanged_multi_os_version_and_narrower_versions_stay_covered() {
    let home = DataHome::new();
    let granted = grant(&home);
    let mut current = installed_reach();
    assert!(granted.covers(&current, false));
    // Order and unpicked entries have no effect on a grant's coverage.
    current.apps.reverse();
    current.sites.reverse();
    current.stores.reverse();
    assert!(granted.covers(&current, false));
    current.apps.remove(0);
    current.sites.clear();
    current.stores.pop();
    assert!(granted.covers(&current, false));
}

#[test]
fn each_reach_kind_and_acting_require_coverage() {
    let home = DataHome::new();
    let mut granted = grant(&home);
    let original = installed_reach();
    let mut extra_app = original.clone();
    let mut another = extra_app.apps[1].clone();
    another.title = "Another Reader".into();
    extra_app.apps.push(another);
    let mut extra_site = original.clone();
    extra_site.sites.push("https://another.test".into());
    let mut extra_store = original.clone();
    extra_store.stores.push("cap/contacts.read@1".into());
    for wider in [extra_app, extra_site, extra_store] {
        assert!(!granted.covers(&wider, false));
        assert!(granted.allowed_reach(&wider, false).is_none());
        let kept = granted.preselected_picks(&wider, |_, _| true);
        assert_eq!(kept, granted.picks);
    }
    assert!(!granted.covers(&original, true));
    assert!(granted.allowed_reach(&original, true).is_none());
    assert_eq!(
        granted.preselected_picks(&original, |_, _| true),
        granted.picks
    );
    granted.acts_allowed = true;
    assert!(granted.covers(&original, true));
    assert!(granted.covers(&original, false));
}

#[test]
fn preselection_requires_byte_equal_identities_and_fresh_store_ids() {
    let home = DataHome::new();
    let mut granted = grant(&home);
    granted.picks.apps.push("Reader".into());
    let mut replacement = installed_reach();
    replacement.apps[0].macos.as_mut().unwrap().bundle_id = "com.example.replacement".into();
    assert!(!granted.covers(&replacement, false));
    assert_eq!(
        granted.preselected_picks(&replacement, |token, id| token == CALENDAR && id == "fresh"),
        Picks {
            mail_address: None,
            apps: vec!["Reader".into()],
            sites: vec!["https://example.com".into()],
            stores: [(CALENDAR.into(), vec!["fresh".into()])].into(),
        }
    );

    let mut changed_other_os = installed_reach();
    changed_other_os.apps[0].windows = None;
    assert!(!granted.covers(&changed_other_os, false));
    let picks = granted.preselected_picks(&changed_other_os, |_, _| false);
    assert_eq!(picks.apps, ["Reader"]);
    assert!(picks.stores.is_empty());

    // Saving only the unchanged app under the new grant does not allow the
    // unpicked replacement even though the new manifest now covers it.
    granted.reach = replacement.clone();
    granted.picks = picks;
    let allowed = granted.allowed_reach(&replacement, false).unwrap();
    assert_eq!(allowed.apps().unwrap(), &replacement.apps[1..]);
}

#[test]
fn dispatch_projects_picks_and_refuses_a_narrowed_kind_without_picks() {
    let home = DataHome::new();
    let granted = grant(&home);
    let mut current = installed_reach();
    let allowed = granted.allowed_reach(&current, false).unwrap();
    assert_eq!(allowed.apps().unwrap(), &current.apps[..1]);
    assert_eq!(allowed.sites().unwrap(), ["https://example.com"]);
    assert_eq!(allowed.store_ids(CALENDAR).unwrap(), ["gone", "fresh"]);
    assert_eq!(allowed.store_ids(MAIL), Err(OutOfReach));

    current.apps.remove(0);
    current.sites.remove(0);
    current.stores.remove(0);
    let allowed = granted.allowed_reach(&current, false).unwrap();
    assert_eq!(allowed.apps(), Err(OutOfReach));
    assert_eq!(allowed.sites(), Err(OutOfReach));
    assert_eq!(allowed.store_ids(CALENDAR), Err(OutOfReach));
    assert_eq!(allowed.store_ids(MAIL), Err(OutOfReach));
    assert_eq!(OutOfReach.code(), "ability_out_of_reach");
}
