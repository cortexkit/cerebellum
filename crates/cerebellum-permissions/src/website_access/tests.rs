use super::*;
use crate::website_grants::BROWSER_GRANT_DECLINE;
use HazardClass::{CredentialFormSubmit, FinancialFormSubmit, UnverifiedFormContents};
use WebsiteAccessOffer::{Browse, Edit, Full};

const FORM_HAZARDS: [HazardClass; 3] = [
    CredentialFormSubmit,
    FinancialFormSubmit,
    UnverifiedFormContents,
];

fn assert_terms(offer: WebsiteAccessOffer, expected: WebsiteAccessOffer) {
    let (severity, hazards): (_, &[_]) = match expected {
        Browse => (Severity::new(2, false, false), &[]),
        Edit => (Severity::new(3, false, false), &[]),
        Full => (Severity::new(4, true, true), &FORM_HAZARDS),
    };
    assert_eq!(offer, expected);
    assert_eq!(offer.severity(), severity);
    assert_eq!(offer.hazards(), hazards);
}

#[test]
fn demand_table_preserves_all_requirements_in_both_modes() {
    assert_eq!(WebsiteAccessMode::default(), WebsiteAccessMode::ByLevel);

    let cases: [(_, _, &[_], _); 9] = [
        (false, false, &[], [Browse, Browse, Edit, Full]),
        (true, false, &[], [Full; 4]),
        (false, true, &[], [Full; 4]),
        (true, true, &[], [Full; 4]),
        (false, false, &[CredentialFormSubmit], [Full; 4]),
        (false, false, &[FinancialFormSubmit], [Full; 4]),
        (false, false, &[UnverifiedFormContents], [Full; 4]),
        (false, false, &FORM_HAZARDS, [Full; 4]),
        (true, true, &FORM_HAZARDS, [Full; 4]),
    ];
    for (credential, financial, hazards, by_level) in cases {
        let hazards: BTreeSet<_> = hazards.iter().copied().collect();
        for (tier, expected) in (1..=4).zip(by_level) {
            let severity = Severity::new(tier, credential, financial);
            let demand = WebsiteAccessDemand::new(severity, &hazards).unwrap();
            assert_eq!(
                demand.allows_all_public(),
                expected != Full,
                "{severity:?}, {hazards:?}"
            );
            for (mode, expected) in [
                (WebsiteAccessMode::ByLevel, expected),
                (WebsiteAccessMode::FullSite, Full),
            ] {
                let offer = demand.offer(mode);
                assert_terms(offer, expected);
                assert!(offer.severity().covers(severity));
                assert!(hazards
                    .iter()
                    .all(|hazard| offer.hazards().contains(hazard)));
            }
        }
    }
}

#[test]
fn ungrantable_tiers_are_refused_before_selecting_a_mode() {
    for tier in [0, 5, 6, u8::MAX] {
        assert!(
            WebsiteAccessDemand::new(Severity::new(tier, false, false), &BTreeSet::new()).is_none()
        );
        assert!(
            WebsiteAccessDemand::new(Severity::new(tier, true, true), &FORM_HAZARDS.into())
                .is_none()
        );
    }
}

#[test]
fn public_alternative_depends_only_on_the_frozen_site_terms_and_granting_ids() {
    let exact = BrowserGrantChoice::SiteThirtyMinutes.option_id();
    let origin = BrowserGrantChoice::OriginAlways.option_id();
    let public = BrowserGrantChoice::AllSitesThirtyMinutes.option_id();
    let public_always = BrowserGrantChoice::AllSitesAlways.option_id();

    for (severity, hazards, expected) in [
        (Severity::new(2, false, false), BTreeSet::new(), Browse),
        (Severity::new(3, false, false), BTreeSet::new(), Edit),
        (Severity::new(4, true, true), FORM_HAZARDS.into(), Edit),
    ] {
        for ids in [&[exact][..], &[origin], &[exact, origin]] {
            assert_eq!(all_public_offer(severity, &hazards, ids), Ok(None));
        }
        for ids in [
            &[exact, public][..],
            &[origin, public_always],
            &[public, public_always, exact, origin],
            &[public],
        ] {
            let offer = all_public_offer(severity, &hazards, ids).unwrap().unwrap();
            assert_terms(offer, expected);
        }
    }
}

#[test]
fn malformed_frozen_terms_do_not_give_a_public_alternative() {
    let exact = BrowserGrantChoice::SiteThirtyMinutes.option_id();
    let public = BrowserGrantChoice::AllSitesThirtyMinutes.option_id();
    let none = BTreeSet::new();
    let unknown = [UnverifiedFormContents].into();
    let all = FORM_HAZARDS.into();

    for (severity, hazards) in [
        (Severity::new(1, false, false), &none),
        (Severity::new(2, true, false), &none),
        (Severity::new(2, false, false), &unknown),
        (Severity::new(3, false, true), &none),
        (Severity::new(3, false, false), &unknown),
        (Severity::new(4, true, false), &all),
        (Severity::new(4, false, true), &all),
        (Severity::new(4, true, true), &none),
        (Severity::new(4, true, true), &unknown),
        (Severity::new(5, true, true), &all),
    ] {
        assert_eq!(
            all_public_offer(severity, hazards, &[exact, public]),
            Err(InvalidFrozenWebsiteOffer)
        );
    }

    for ids in [
        &[][..],
        &[exact, exact],
        &[public, exact, public],
        &[public, "unknown_grant_id"],
        &[public, BROWSER_GRANT_DECLINE],
    ] {
        assert_eq!(
            all_public_offer(Severity::new(2, false, false), &none, ids),
            Err(InvalidFrozenWebsiteOffer)
        );
    }
}
