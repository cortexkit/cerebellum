use super::*;
use crate::{
    ability_catalog::reconcile::tests::{answer_empty_catalog, Home},
    ability_grants::{AppReach, MacosIdentity},
};

const INSTALLED: &str = "@example/ability-mail-app";

fn app_row() -> GrantRow {
    let mut row = row(builtin_manifest(Token::Calendar));
    row.ability = INSTALLED.into();
    row.reach.stores.clear();
    row.reach.apps.push(AppReach {
        title: "Synthetic app".into(),
        macos: Some(MacosIdentity {
            bundle_id: "COM.Apple.Mail".into(),
            team_id: None,
        }),
        windows: None,
        linux: None,
    });
    row.picks.apps.push("Synthetic app".into());
    row.reach_digest = "sha256:synthetic-mail-app".into();
    row
}

/// A published snapshot in scratch storage. No package is opened: list reads the
/// applied reach digest and covered grant, not the package copy or the app.
fn load_catalog(
    home: &Home,
    f: &mut Fixture,
    row: &GrantRow,
    root: bool,
    reviewed: bool,
    changes: Value,
) -> Arc<reconcile::Reconciler> {
    let digest = "a".repeat(64);
    let member = json!({"bytes":1,"sha256":digest});
    let mut entry = json!({
        "incarnation":"synthetic", "title":"Synthetic ability",
        "copy":{
            "pin":{"name":row.ability,"version":"1.0.0","kind":"ability",
                "manifest_sha256":digest,"archive_sha256":digest,"root":root},
            "manifest":member,"ability":member,"module":member,
        },
        "reach_digest":row.reach_digest,"acts":false,"unsupported":null,"revoked":false,
    });
    entry
        .as_object_mut()
        .unwrap()
        .extend(changes.as_object().unwrap().clone());
    let applied = json!({
        "revision":1,"generation_id":"synthetic","packages":{(&row.ability):entry},
    });
    load_snapshot(home, f, applied, reviewed)
}

fn load_snapshot(
    home: &Home,
    f: &mut Fixture,
    applied: Value,
    reviewed: bool,
) -> Arc<reconcile::Reconciler> {
    let grants = Arc::clone(
        f.planes
            .management
            .abilities
            .ability_grants
            .as_ref()
            .unwrap(),
    );
    let installation = home.load_applied_fixture(applied, grants, reviewed);
    f.planes.catalog = Some(home.consumer(&installation));
    installation
}

#[tokio::test]
async fn catalog_only_counts_a_covering_active_unshadowed_root_with_an_actual_pick() {
    let mut f = Fixture::on(Platform::MacOs, vec![]);
    bind_desktop(&f).await;
    let home = Home::new();
    let mail_app = app_row();
    for (root, reviewed, changes, expected) in [
        (true, true, json!({}), "granted"),
        (true, false, json!({}), "unknown"),
        (false, true, json!({}), "none"),
        (true, true, json!({"unlocked":true}), "unknown"),
        (true, true, json!({"revoked":true}), "none"),
        (true, true, json!({"unlocked":true,"revoked":true}), "none"),
        (
            true,
            true,
            json!({"unsupported":"platform_unlisted"}),
            "none",
        ),
        (
            true,
            true,
            json!({"unsupported":"reach_unenforceable"}),
            "none",
        ),
        (true, true, json!({"reach_digest":"sha256:changed"}), "none"),
        (true, true, json!({"acts":true}), "none"),
    ] {
        load_catalog(&home, &mut f, &mail_app, root, reviewed, changes);
        seed(&f, std::slice::from_ref(&mail_app));
        let reply = expect(&f, AGENT, expected).await;
        assert!(!reply.to_string().contains("Synthetic app"));
    }

    load_catalog(
        &home,
        &mut f,
        &mail_app,
        true,
        true,
        json!({"unlocked":true}),
    );
    let mut unchecked = mail_app.clone();
    unchecked.picks.apps.clear();
    seed(&f, &[unchecked]);
    expect(&f, AGENT, "none").await;
    let mut unrelated = mail_app.clone();
    unrelated.reach.apps[0].macos.as_mut().unwrap().bundle_id = "com.example.reader".into();
    seed(&f, &[unrelated]);
    expect(&f, AGENT, "none").await;

    seed(&f, &[mail_app, reader()]);
    expect(&f, AGENT, "granted").await;

    let mut shadowed = app_row();
    shadowed.ability = MAIL.into();
    load_catalog(
        &home,
        &mut f,
        &shadowed,
        true,
        true,
        json!({"unlocked":true}),
    );
    seed(&f, &[shadowed]);
    expect(&f, AGENT, "none").await;
}

#[tokio::test]
async fn catalog_uncertainty_before_first_refresh_with_a_restored_mail_grant() {
    let mut f = Fixture::on(Platform::MacOs, vec![]);
    bind_desktop(&f).await;
    let home = Home::new();
    let restored = load_snapshot(
        &home,
        &mut f,
        json!({"revision":0,"generation_id":null,"packages":{}}),
        true,
    );
    assert!(restored.never_refreshed());
    let mail_app = app_row();
    seed(&f, std::slice::from_ref(&mail_app));

    let reply = expect(&f, AGENT, "unknown").await;
    assert!(!reply.to_string().contains(INSTALLED));

    let mut unpicked = mail_app.clone();
    unpicked.picks.apps.clear();
    seed(&f, &[unpicked]);
    expect(&f, AGENT, "none").await;

    let mut retired = reader();
    retired.ability = INSTALLED.into();
    let token = "macos:mail.accounts/v1";
    retired.reach.stores = vec![token.into()];
    retired.picks.stores = [(token.into(), vec!["retired-synthetic".into()])].into();
    seed(&f, &[retired]);
    expect(&f, AGENT, "none").await;

    seed(&f, &[mail_app.clone(), reader()]);
    expect(&f, AGENT, "granted").await;

    load_snapshot(
        &home,
        &mut f,
        json!({"revision":2,"generation_id":null,"packages":{}}),
        true,
    );
    seed(&f, &[mail_app]);
    let confirmed = expect(&f, AGENT, "none").await;
    assert_eq!(
        reply["result"]["abilities"],
        confirmed["result"]["abilities"]
    );
}

#[tokio::test]
async fn catalog_uncertainty_while_an_empty_view_of_a_live_mail_root_is_confirmed() {
    let mut f = Fixture::on(Platform::MacOs, vec![]);
    bind_desktop(&f).await;
    let home = Home::new();
    let mail_app = app_row();
    let active = load_catalog(&home, &mut f, &mail_app, true, true, json!({}));
    seed(&f, std::slice::from_ref(&mail_app));
    let before = expect(&f, AGENT, "granted").await;

    answer_empty_catalog(&active, 2).await;
    assert!(matches!(
        active.select(INSTALLED),
        Err(reconcile::SelectionError::Checking)
    ));
    let during = expect(&f, AGENT, "unknown").await;
    assert_eq!(before["result"]["abilities"], during["result"]["abilities"]);

    let mut unpicked = mail_app.clone();
    unpicked.picks.apps.clear();
    seed(&f, &[unpicked]);
    expect(&f, AGENT, "none").await;
    seed(&f, &[mail_app, reader()]);
    expect(&f, AGENT, "granted").await;
}
