//! Saves that only take something away from an ability without changes ask
//! nobody, and can't bring back what was withdrawn in the meantime.

use super::grant::{confirmed_lines, grant_lines};
use super::grant_items::{fixture, items, notices, NOTES};
use super::organizer_saves::{
    batch, confirmed, hold_commit, saved_items, single, unasked, unasked_while,
};
use super::*;

const MESSAGES: &str = "@cortexkit/ability-messages";
const ALL: &str = "all";
const ADA: &str = "h:+15550110000";
const BEA: &str = "h:bea@example.com";
const SITES: &str = "@example/ability-sites";
const SITE_SUMMARY: &str = "Turn on Sites for this Fonso";

fn granted() -> Value {
    json!({"result": {"state": "granted"}})
}

fn reads(f: &Fixture) -> usize {
    f.source_calls.load(Ordering::SeqCst)
}

fn picks(f: &Fixture, ability: &str) -> Option<Picks> {
    let row = f.store().snapshot(AGENT, ability).unwrap().row?;
    Some(row.picks)
}

/// The saved picks of a grant that reaches this store alone.
fn places(f: &Fixture, ability: &str, token: Token) -> Vec<String> {
    picks(f, ability).unwrap().stores[token.as_str()].clone()
}

/// A Mac whose Messages lists every chat and three addresses, with this grant
/// saved.
fn messages(saved: &[&str]) -> Fixture {
    let listed = [ALL, ADA, BEA, "h:cyd@example.com"].map(|id| ScopeChoice {
        id: id.into(),
        label: id.into(),
        account: None,
        kind: None,
        detail: None,
    });
    let f = Fixture::on(Platform::MacOs, listed.into());
    save(&f, Token::Messages, saved);
    f
}

/// Save a grant of the built-in ability that reaches `token`.
fn save(f: &Fixture, token: Token, ids: &[&str]) {
    let version = AbilityVersion::from_package(&parse_builtin(builtin_manifest(token)).unwrap());
    let stamp = f.store().snapshot(AGENT, &version.ability).unwrap().stamp;
    let row = GrantRow {
        agent_id: AGENT.into(),
        ability: version.ability,
        reach: version.reach,
        reach_digest: version.reach_digest,
        acts_allowed: version.acts,
        picks: Picks {
            apps: vec![],
            sites: vec![],
            stores: [(
                token.as_str().into(),
                ids.iter().map(|id| (*id).into()).collect(),
            )]
            .into(),
        },
        granted_at_ms: 1,
        machine_uuid: None,
    };
    f.store().compare_and_write(row, stamp).unwrap().unwrap();
}

/// A grant request picking the listed Messages choices named by their ids.
async fn pick_messages(f: &Fixture, ids: &[&str]) -> Value {
    let offer = call(
        &f.planes,
        CHOICES,
        json!({"agent_id": AGENT, "ability": MESSAGES}),
    )
    .await;
    let options = offer["result"]["sections"][0]["options"].as_array();
    let picked: Vec<_> = ids
        .iter()
        .map(|id| {
            let named = |option: &&Value| option["label"] == *id;
            options.unwrap().iter().find(named).unwrap()["id"].clone()
        })
        .collect();
    single(json!({
        "ability": MESSAGES,
        "reach_digest": offer["result"]["reach_digest"],
        "picks": {"conversation": picked},
    }))
}

fn make_messages_unreadable(f: &mut Fixture) {
    Arc::get_mut(&mut f.planes.management)
        .unwrap()
        .abilities
        .abilities =
        crate::ability::AbilityPlane::unreadable_for_access_tests(Platform::MacOs).into();
}

#[tokio::test]
async fn messages_narrow_from_every_chat_to_addresses_without_asking_and_never_back() {
    let f = messages(&[ALL]);
    let before = reads(&f);
    let two = pick_messages(&f, &[ADA, BEA]).await;
    let one_listing = reads(&f) - before;
    let one = pick_messages(&f, &[BEA]).await;
    let every = pick_messages(&f, &[ALL]).await;

    // The same choice again gives nothing.
    let before = reads(&f);
    assert_eq!(unasked(&f, &every).await, granted());
    assert_eq!(reads(&f), before);

    // Only the live list can tell which addresses the ids stand for.
    assert_eq!(unasked(&f, &two).await, granted());
    assert_eq!(reads(&f), before + one_listing);
    assert_eq!(places(&f, MESSAGES, Token::Messages), [ADA, BEA]);
    assert_eq!(
        grant_lines(&f).await[1..],
        confirmed_lines(&[MESSAGES], None)[1..]
    );

    let before = reads(&f);
    assert_eq!(unasked(&f, &one).await, granted());
    assert_eq!(reads(&f), before);
    assert_eq!(places(&f, MESSAGES, Token::Messages), [BEA]);

    let summary = "Turn on Messages for this Fonso: “h:+15550110000” and “h:bea@example.com”";
    assert_eq!(confirmed(&f, &two, summary, || ()).await, granted());
    let summary = "Turn on Messages for this Fonso (all chats)";
    assert_eq!(confirmed(&f, &every, summary, || ()).await, granted());
    assert_eq!(places(&f, MESSAGES, Token::Messages), [ALL]);
}

#[tokio::test]
async fn an_address_id_nothing_explains_refuses_the_whole_save() {
    let f = messages(&[ALL]);
    let known = pick_messages(&f, &[ADA]).await;
    let ada = &known["picks"]["conversation"][0];
    let every = pick_messages(&f, &[ALL]).await["picks"]["conversation"][0].clone();
    for (picked, reason) in [
        (json!(["unknown"]), "not_offered"),
        (json!([ada, "unknown"]), "not_offered"),
        (json!([every, ada]), "exclusive_conflict"),
    ] {
        let mut params = known.clone();
        params["picks"]["conversation"] = picked;
        assert_eq!(unasked(&f, &params).await, invalid("picks", reason));
        assert_eq!(places(&f, MESSAGES, Token::Messages), [ALL]);
    }
    assert!(notices(&f).is_empty());
}

#[tokio::test]
async fn unreadable_messages_block_only_naming_new_addresses() {
    let mut f = messages(&[ALL]);
    let two = pick_messages(&f, &[ADA, BEA]).await;
    let one = pick_messages(&f, &[ADA]).await;
    make_messages_unreadable(&mut f);
    let mut unavailable = refusal("ability_store_unavailable");
    unavailable["detail"] =
        json!({"token": Token::Messages.as_str(), "reason": "ability_source_failed"});
    assert_eq!(unasked(&f, &one).await, unavailable);
    assert_eq!(places(&f, MESSAGES, Token::Messages), [ALL]);

    // An older grant can hold another spelling of the same address.
    save(&f, Token::Messages, &["h:+1 (555) 011-0000", BEA]);
    assert_eq!(unasked(&f, &two).await, granted());
    assert_eq!(unasked(&f, &one).await, granted());
    assert_eq!(places(&f, MESSAGES, Token::Messages), [ADA]);
    assert_eq!(unasked(&f, &two).await, unavailable);

    save(&f, Token::Messages, &[ALL]);
    let off = json!({"agent_id": AGENT, "ability": MESSAGES});
    assert_eq!(
        call(&f.planes, REVOKE, off).await,
        json!({"result": {"state": "none"}})
    );
    assert!(picks(&f, MESSAGES).is_none());
}

/// A request for these calendars, by the ids a live offer gives them.
fn calendar(ids: &[&str]) -> Value {
    let version =
        AbilityVersion::from_package(&parse_builtin(builtin_manifest(Token::Calendar)).unwrap());
    let ids: Vec<_> = ids
        .iter()
        .map(|id| earlier_option_id(Token::Calendar, id))
        .collect();
    json!({
        "ability": ABILITY,
        "reach_digest": version.reach_digest,
        "picks": {"calendar": ids},
    })
}

#[tokio::test]
async fn dropping_a_calendar_on_a_computer_without_changes_asks_nobody() {
    let f = Fixture::new();
    // One saved calendar is gone, so a live read would refuse it.
    f.seed(true, &["gone", "live"]);
    let before = reads(&f);
    for kept in [&["live", "gone"][..], &["gone"], &["gone"]] {
        assert_eq!(unasked(&f, &single(calendar(kept))).await, granted());
        assert_eq!(places(&f, ABILITY, Token::Calendar), kept);
    }
    assert_eq!(reads(&f), before);

    // A swap gives a new calendar, though there are no more than before.
    let summary = "Turn on Calendar for this Fonso: “Work · 1”";
    let swapped = single(calendar(&["live"]));
    assert_eq!(confirmed(&f, &swapped, summary, || ()).await, granted());

    // A grant that covers nothing any more can't stand for its picks.
    f.seed(false, &["live"]);
    assert_eq!(confirmed(&f, &swapped, summary, || ()).await, granted());
}

/// A fixture that resolves a package reaching three sites, with its manifest.
fn site_fixture() -> (Fixture, Arc<Mutex<Value>>) {
    let mut f = Fixture::new();
    let mut manifest: Value = serde_json::from_slice(builtin_manifest(Token::Calendar)).unwrap();
    manifest["name"] = json!(SITES);
    manifest["title"] = json!("Sites");
    manifest["reach"]["stores"] = json!([]);
    manifest["reach"]["sites"] = json!([
        "https://a.example.com",
        "https://b.example.com",
        "https://c.example.com"
    ]);
    let manifest = Arc::new(Mutex::new(manifest));
    let current = manifest.clone();
    cerebellum_ability_service::for_tests::ability::set_resolve(
        &mut Arc::get_mut(&mut f.planes.management).unwrap().abilities,
        Some(Box::new(move |name| {
            let bytes = serde_json::to_vec(&*current.lock().unwrap()).unwrap();
            (name == SITES).then(|| parse_builtin(&bytes).unwrap())
        })),
    );
    (f, manifest)
}

/// A request for these sites, by their place in the sorted reach.
async fn sites(f: &Fixture, picked: &[&str]) -> Value {
    let offer = call(
        &f.planes,
        CHOICES,
        json!({"agent_id": AGENT, "ability": SITES}),
    )
    .await;
    json!({
        "ability": SITES,
        "reach_digest": offer["result"]["reach_digest"],
        "picks": {"sites": picked},
    })
}

#[tokio::test]
async fn dropping_a_site_asks_nobody_and_adding_one_does() {
    let (f, _) = site_fixture();
    for (picked, saved, asks) in [
        (&["0", "2"][..], &["a", "c"][..], true),
        (&["2", "0"], &["c", "a"], false),
        (&["2"], &["c"], false),
        (&["1"], &["b"], true),
        (&["1", "2"], &["b", "c"], true),
    ] {
        let params = single(sites(&f, picked).await);
        let reply = if asks {
            confirmed(&f, &params, SITE_SUMMARY, || ()).await
        } else {
            unasked(&f, &params).await
        };
        assert_eq!(reply, granted());
        let saved: Vec<_> = saved
            .iter()
            .map(|site| format!("https://{site}.example.com"))
            .collect();
        assert_eq!(picks(&f, SITES).unwrap().sites, saved);
    }
}

#[tokio::test]
async fn an_updated_ability_asks_even_when_a_site_is_dropped() {
    for update in ["more", "fewer", "acts"] {
        let (f, manifest) = site_fixture();
        let both = single(sites(&f, &["0", "1"]).await);
        assert_eq!(
            confirmed(&f, &both, SITE_SUMMARY, || ()).await,
            granted(),
            "{update}"
        );
        {
            let mut manifest = manifest.lock().unwrap();
            let sites = manifest["reach"]["sites"].as_array_mut().unwrap();
            match update {
                "more" => sites.push(json!("https://d.example.com")),
                // The saved grant still covers this version, but the person
                // approved another reach.
                "fewer" => drop(sites.pop()),
                _ => manifest["operations"][0]["acts"] = json!(true),
            }
        }
        let one = single(sites(&f, &["0"]).await);
        assert_eq!(
            confirmed(&f, &one, SITE_SUMMARY, || ()).await,
            granted(),
            "{update}"
        );
        assert_eq!(unasked(&f, &one).await, granted(), "{update}");
    }
}

/// Calendar and Notes with both of their choices saved.
async fn calendar_and_notes() -> Fixture {
    let f = fixture();
    f.seed(true, &["live", "other"]);
    let mut both = items(&f, &[(NOTES, 0)]).await;
    both["items"][0]["picks"]["apps"] = json!(["0", "1"]);
    let summary = "Turn on Notes for this Fonso";
    assert_eq!(
        confirmed(&f, &both, summary, || ()).await,
        saved_items(&[(NOTES, None)])
    );
    notices(&f);
    f
}

#[tokio::test]
async fn a_batch_asks_for_everything_as_soon_as_one_item_gives_something() {
    let f = calendar_and_notes().await;
    let both = [(ABILITY, None), (NOTES, None)];
    let writer = items(&f, &[(NOTES, 1)]).await["items"][0].clone();
    let editor = items(&f, &[(NOTES, 0)]).await["items"][0].clone();

    let only_drops = batch(&[calendar(&["live"]), writer]);
    assert_eq!(unasked(&f, &only_drops).await, saved_items(&both));
    assert_eq!(places(&f, ABILITY, Token::Calendar), ["live"]);
    assert_eq!(picks(&f, NOTES).unwrap().apps, ["Writer"]);
    assert_eq!(notices(&f).len(), 2);

    let one_new = batch(&[calendar(&["live"]), editor]);
    let summary = "Turn on Calendar and Notes for this Fonso";
    assert_eq!(
        confirmed(&f, &one_new, summary, || ()).await,
        saved_items(&both)
    );
    assert_eq!(picks(&f, NOTES).unwrap().apps, ["Editor"]);
}

#[tokio::test]
async fn a_withdrawal_in_the_meantime_is_not_undone_by_a_save_that_asked_nobody() {
    for in_batch in [false, true] {
        for meanwhile in ["removed", "narrowed"] {
            let mut f = calendar_and_notes().await;
            let notes = items(&f, &[(NOTES, 1)]).await["items"][0].clone();
            let params = if in_batch {
                batch(&[notes, calendar(&["live"])])
            } else {
                single(calendar(&["live"]))
            };
            let hold = hold_commit(&mut f);
            let (reply, ()) = unasked_while(&f, hold, &params, || match meanwhile {
                "removed" => drop(f.store().revoke(AGENT, ABILITY).unwrap()),
                _ => f.seed(true, &["other"]),
            })
            .await;
            let case = format!("{meanwhile}, batch: {in_batch}");
            let mut expected = refusal("ability_changed");
            if in_batch {
                expected["detail"] = json!({"ability": ABILITY});
            }
            assert_eq!(reply, expected, "{case}");
            match meanwhile {
                "removed" => assert!(picks(&f, ABILITY).is_none(), "{case}"),
                _ => assert_eq!(places(&f, ABILITY, Token::Calendar), ["other"], "{case}"),
            }
            assert_eq!(picks(&f, NOTES).unwrap().apps, ["Editor", "Writer"]);
            assert!(notices(&f).is_empty(), "{case}");
        }
    }

    // The same holds when the live list was read to find the addresses.
    let mut f = messages(&[ALL]);
    let one = pick_messages(&f, &[ADA]).await;
    let hold = hold_commit(&mut f);
    let (reply, _) = unasked_while(&f, hold, &one, || {
        f.store().revoke(AGENT, MESSAGES).unwrap()
    })
    .await;
    assert_eq!(reply, refusal("ability_changed"));
    assert!(picks(&f, MESSAGES).is_none());
}
