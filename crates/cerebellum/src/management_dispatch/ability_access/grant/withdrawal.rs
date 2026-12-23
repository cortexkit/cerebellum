//! Which saves only take something away, decided from the saved grant alone.

use std::collections::{BTreeMap, BTreeSet};

use cerebellum_ability::{Platform, Token};

use crate::ability_grants::{
    card_picks::OfferedPicks,
    turn_on::{map_picks, Settlement},
    GrantRow, Picks,
};

/// The requested picks when `saved` already allows all of them, checked by
/// option id without reading a store. `saved` has the reach of the current
/// version.
///
/// `Ok(None)` when a pick is new, or when the saved grant alone can't tell: a
/// grant of a whole store doesn't name the places in it. A malformed selection
/// is refused as [`map_picks`] refuses it.
pub(super) fn withdrawn_picks(
    saved: &GrantRow,
    platform: Platform,
    requested: &BTreeMap<String, Vec<String>>,
) -> Result<Option<Picks>, Settlement> {
    let reach = &saved.reach;
    for (section, ids) in requested {
        let known = match section.as_str() {
            "apps" => !reach.apps.is_empty(),
            "sites" => !reach.sites.is_empty(),
            "app_commands" => !reach.app_commands.is_empty(),
            section => reach
                .stores
                .iter()
                .filter_map(|store| Token::parse(store))
                .any(|token| token.info().scope_key == section),
        };
        if !known || ids.iter().collect::<BTreeSet<_>>().len() != ids.len() {
            return Err(Settlement::NotOffered);
        }
    }
    if requested.values().all(Vec::is_empty) {
        return Err(Settlement::NoPicks);
    }
    let Some(offer) = OfferedPicks::from_saved(saved, platform) else {
        return Ok(None);
    };
    // The offer has no section for a store without saved picks.
    let requested: BTreeMap<_, _> = requested
        .iter()
        .filter(|(_, ids)| !ids.is_empty())
        .map(|(section, ids)| (section.clone(), ids.clone()))
        .collect();
    let unknown = requested
        .iter()
        .any(|(section, ids)| ids.iter().any(|id| offer.target(section, id).is_none()));
    if unknown {
        return Ok(None);
    }
    let picks = map_picks(&offer, &requested)?;
    Ok(picks.within(&saved.picks).then_some(picks))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ability_grants::{card_picks, turn_on::AbilityVersion};
    use cerebellum_ability::{
        package::{builtin_manifest, parse_builtin},
        page::ScopeChoice,
    };
    use serde_json::{json, Value};

    /// A saved grant of this reach with these picks.
    fn saved(reach: &Value, picks: &Value) -> GrantRow {
        let mut manifest: Value =
            serde_json::from_slice(builtin_manifest(Token::Calendar)).unwrap();
        manifest["reach"] = reach.clone();
        let package = parse_builtin(&serde_json::to_vec(&manifest).unwrap()).unwrap();
        let version = AbilityVersion::from_package(&package);
        serde_json::from_value(json!({
            "agent_id": "test-fonso",
            "ability": version.ability,
            "reach": version.reach,
            "picks": picks,
            "reach_digest": version.reach_digest,
            "acts_allowed": version.acts,
            "granted_at_ms": 1,
            "machine_uuid": "test-computer",
        }))
        .unwrap()
    }

    fn saved_in(token: Token, ids: &[&str]) -> GrantRow {
        saved(
            &json!({"apps": [], "sites": [], "stores": [token.as_str()]}),
            &json!({"apps": [], "sites": [], "stores": {(token.as_str()): ids}}),
        )
    }

    /// The ids of a live settings offer that lists `ids`, in this order.
    async fn option_ids(row: &GrantRow, section: &str, ids: &[&str]) -> Vec<String> {
        let listed: Vec<_> = ids
            .iter()
            .map(|id| ScopeChoice {
                id: (*id).into(),
                label: (*id).into(),
                account: None,
                kind: None,
                detail: None,
            })
            .collect();
        let offer = card_picks::build(
            &row.reach,
            Platform::MacOs,
            card_picks::Surface::Settings,
            |_| None,
            |_| std::future::ready(Ok(listed.clone())),
        )
        .await
        .unwrap();
        ids.iter()
            .map(|wanted| {
                let sections = &offer.card_picks.sections;
                let options = &sections.iter().find(|s| s.key == section).unwrap().options;
                let named = |id: &String| match offer.target(section, id).unwrap() {
                    card_picks::Target::Store { id, .. }
                    | card_picks::Target::Site(id)
                    | card_picks::Target::App(id) => id == *wanted,
                    card_picks::Target::AppCommand(_) => false,
                };
                let option = options.iter().find(|option| named(&option.id));
                option.unwrap().id.clone()
            })
            .collect()
    }

    fn check(row: &GrantRow, picked: &[(&str, &[&str])]) -> Result<Option<Picks>, Settlement> {
        let requested = picked
            .iter()
            .map(|(section, ids)| {
                (
                    (*section).into(),
                    ids.iter().map(|id| (*id).into()).collect(),
                )
            })
            .collect();
        withdrawn_picks(row, Platform::MacOs, &requested)
    }

    #[tokio::test]
    async fn only_saved_places_are_withdrawn_and_a_malformed_selection_is_refused() {
        let row = saved_in(Token::Calendar, &["home", "work"]);
        let ids = option_ids(&row, "calendar", &["home", "work"]).await;
        let (home, work) = (ids[0].as_str(), ids[1].as_str());
        let check = |section: &str, picked: &[&str]| {
            check(&row, &[(section, picked)])
                .map(|picks| picks.map(|picks| picks.stores[Token::Calendar.as_str()].clone()))
        };
        let places = |ids: &[&str]| Ok(Some(ids.iter().map(|id| (*id).to_owned()).collect()));

        // The same places in any order give nothing, and neither do fewer.
        assert_eq!(check("calendar", &[work, home]), places(&["work", "home"]));
        assert_eq!(check("calendar", &[work]), places(&["work"]));
        // A swap adds a pick, however few are left.
        assert_eq!(check("calendar", &["other"]), Ok(None));
        assert_eq!(check("calendar", &[home, "other"]), Ok(None));
        for (section, picked, refused) in [
            ("reminders", &[home][..], Settlement::NotOffered),
            ("apps", &["0"], Settlement::NotOffered),
            ("calendar", &[home, home], Settlement::NotOffered),
            ("calendar", &[], Settlement::NoPicks),
        ] {
            assert_eq!(check(section, picked), Err(refused));
        }
    }

    #[tokio::test]
    async fn apps_and_sites_count_by_what_was_picked_not_by_what_the_ability_reaches() {
        let row = saved(
            &json!({
                "apps": [
                    {"title": "Writer", "macos": {"bundle_id": "org.example.writer"}},
                    {"title": "Editor", "macos": {"bundle_id": "org.example.editor"}},
                ],
                "sites": ["https://a.example", "https://b.example"],
                "stores": [],
            }),
            &json!({"apps": ["Writer"], "sites": ["https://a.example"], "stores": {}}),
        );
        let writer = option_ids(&row, "apps", &["Writer"]).await.remove(0);
        let editor = option_ids(&row, "apps", &["Editor"]).await.remove(0);
        let sites = option_ids(&row, "sites", &["https://a.example", "https://b.example"]).await;
        let (a, b) = (&sites[0], &sites[1]);

        for picked in [
            &[("apps", &[writer.as_str()][..]), ("sites", &[a])][..],
            &[("apps", &[&writer])],
            &[("apps", &[&writer]), ("sites", &[])],
            &[("sites", &[a])],
        ] {
            assert!(check(&row, picked).unwrap().is_some(), "{picked:?}");
        }
        for picked in [
            &[("apps", &[editor.as_str()][..])][..],
            &[("apps", &[&writer, &editor])],
            &[("sites", &[b])],
            &[("apps", &[&writer]), ("sites", &[a, b])],
        ] {
            assert_eq!(check(&row, picked), Ok(None), "{picked:?}");
        }
    }

    #[tokio::test]
    async fn addresses_are_recognized_in_every_spelling_but_a_whole_store_names_none() {
        let conversation = |row: &GrantRow, picked: &[&str]| {
            check(row, &[("conversation", picked)])
                .map(|picks| picks.map(|picks| picks.stores[Token::Messages.as_str()].clone()))
        };
        let ada = "h:+15550110000";
        let row = saved_in(
            Token::Messages,
            &["h:+1 (555) 011-0000", "h:bea@example.com"],
        );
        let ids = option_ids(&row, "conversation", &["all", ada, "h:cyd@example.com"]).await;
        let (all, ada_id, cyd) = (&ids[0], &ids[1], &ids[2]);
        assert_eq!(conversation(&row, &[ada_id]), Ok(Some(vec![ada.into()])));
        assert_eq!(conversation(&row, &[ada_id, cyd]), Ok(None));
        assert_eq!(conversation(&row, &[all]), Ok(None));

        let row = saved_in(Token::Messages, &["all"]);
        assert_eq!(conversation(&row, &[all]), Ok(Some(vec!["all".into()])));
        assert_eq!(conversation(&row, &[ada_id]), Ok(None));
    }

    #[test]
    fn a_whole_store_allows_its_places_and_never_the_other_way_round() {
        let picks = |ids: &[&str]| saved_in(Token::Messages, ids).picks;
        let (all, ada) = (picks(&["all"]), picks(&["h:ada@example.com"]));
        assert!(ada.within(&all));
        assert!(all.within(&all));
        assert!(!all.within(&ada));
        // The reader refuses "all" next to other ids, so that allows nothing.
        assert!(!ada.within(&picks(&["all", "h:ada@example.com"])));
        // Only a store that declares such an id has one.
        let calendar = |id| saved_in(Token::Calendar, &[id]).picks;
        assert!(!calendar("home").within(&calendar("all")));
    }
}
