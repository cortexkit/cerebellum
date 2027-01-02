//! Every kind of access, step, browser, list of sites and reach of a website card.

use super::Sample;
use crate::cingulate_client::card::CardKind;
use crate::management::website_offer::{self, Reach};
use crate::management::BrowserGrantChoice::{self, *};
use crate::website_access::WebsiteAccessOffer::{self, *};

const EVERY: &[BrowserGrantChoice] = &[
    SiteThirtyMinutes,
    OriginAlways,
    AllSitesThirtyMinutes,
    AllSitesAlways,
];
const SITE: &[BrowserGrantChoice] = &[SiteThirtyMinutes, OriginAlways];

pub(super) fn cards() -> Vec<Sample> {
    let cedar = cerebellum_permissions::consent_card::Fonso::named("agent-cedar", "Cedar");
    let own = |name, origins: &[&str], site, choices, escalation, reach: &Reach, embedded| Sample {
        name,
        kind: Some(CardKind::WebsiteAccessInCall),
        body: website_offer::sample_question(
            origins,
            site,
            choices,
            escalation,
            reach,
            embedded,
            match name {
                "website-exact" | "website-with-a-local-page-for-an-unnamed-fonso" => None,
                _ => cedar.as_ref(),
            },
        ),
    };
    let yours = |name, origin, site: WebsiteAccessOffer, choices, escalation| Sample {
        name,
        kind: Some(CardKind::UserBrowserSite),
        body: cerebellum_chrome::for_tests::policy::site_question(
            origin,
            site,
            website_offer::public_of(site, choices),
            choices,
            escalation,
            cedar.as_ref(),
        ),
    };
    let unsaid = &Reach::Unsaid;
    let one = &["https://example.com"][..];
    let computers = &Reach::AllComputers(vec!["studio".into(), "laptop".into()]);
    let long: Vec<_> = (0..9)
        .map(|index| format!("https://a-rather-long-name-of-a-shop-{index}.org"))
        .collect();
    let long: Vec<_> = long.iter().map(String::as_str).collect();
    let mut long_mixed = long.clone();
    long_mixed.insert(4, "http://localhost:3000");
    let long_exact: Vec<_> = (0..9)
        .map(|index| format!("https://a-rather-long-name-of-a-shop-{index}.example:8443"))
        .collect();
    let long_exact: Vec<_> = long_exact.iter().map(String::as_str).collect();
    let many: Vec<_> = (0..21)
        .map(|index| format!("https://some-shop-{index}.org"))
        .collect();
    let many: Vec<_> = many.iter().map(String::as_str).collect();
    let mixed = &[
        "http://localhost:3000",
        "https://example.com",
        "https://example.org",
        "https://10.0.0.5",
    ][..];
    vec![
        own("website-browse", one, Browse, EVERY, false, unsaid, false),
        own("website-edit", one, Edit, EVERY, false, unsaid, false),
        own("website-full", one, Full, EVERY, false, unsaid, false),
        own(
            "website-browse-site",
            one,
            Browse,
            SITE,
            false,
            unsaid,
            false,
        ),
        own("website-edit-site", one, Edit, SITE, false, unsaid, false),
        own("website-full-site", one, Full, SITE, false, unsaid, false),
        own("website-edit-more", one, Edit, EVERY, true, unsaid, false),
        own(
            "website-edit-more-site",
            one,
            Edit,
            SITE,
            true,
            unsaid,
            false,
        ),
        own("website-full-more", one, Full, EVERY, true, unsaid, false),
        own(
            "website-full-more-site",
            one,
            Full,
            SITE,
            true,
            unsaid,
            false,
        ),
        own(
            "website-on-this-computer",
            one,
            Edit,
            EVERY,
            false,
            &Reach::ThisComputer,
            false,
        ),
        own(
            "website-on-all-computers",
            one,
            Edit,
            EVERY,
            false,
            computers,
            false,
        ),
        own(
            "website-with-a-local-page",
            one,
            Edit,
            SITE,
            false,
            unsaid,
            true,
        ),
        own(
            "website-with-a-local-page-for-an-unnamed-fonso",
            one,
            Edit,
            SITE,
            false,
            unsaid,
            true,
        ),
        own(
            "website-exact",
            &["http://localhost:3000"],
            Edit,
            SITE,
            false,
            unsaid,
            false,
        ),
        own(
            "websites-exact",
            &["http://localhost:3000", "https://example.com:8443"],
            Edit,
            SITE,
            false,
            unsaid,
            false,
        ),
        own(
            "websites-with-subdomains",
            &["https://example.com", "https://example.org"],
            Edit,
            SITE,
            false,
            unsaid,
            false,
        ),
        own(
            "websites-of-one-domain",
            &["https://example.com", "https://shop.example.com"],
            Edit,
            SITE,
            false,
            unsaid,
            false,
        ),
        own(
            "websites-of-two-domains",
            &["https://shop.example.com", "https://help.example.org"],
            Edit,
            SITE,
            false,
            unsaid,
            false,
        ),
        own(
            "websites-one-with-subdomains",
            &["https://example.com", "http://localhost:3000"],
            Edit,
            SITE,
            false,
            unsaid,
            false,
        ),
        own(
            "website-too-long",
            &[&format!("https://{0}.{0}.{0}.example.org", "a".repeat(60))],
            Edit,
            SITE,
            false,
            unsaid,
            false,
        ),
        own("websites-mixed", mixed, Edit, SITE, false, computers, false),
        own("websites-too-long", &long, Edit, SITE, false, unsaid, false),
        own(
            "websites-too-long-exact",
            &long_exact,
            Edit,
            SITE,
            false,
            unsaid,
            false,
        ),
        own(
            "websites-too-long-mixed",
            &long_mixed,
            Edit,
            SITE,
            false,
            &Reach::ThisComputer,
            false,
        ),
        own(
            super::TOO_MANY_SITES,
            &many,
            Edit,
            SITE,
            false,
            unsaid,
            false,
        ),
        yours("your-chrome-browse", one[0], Browse, EVERY, false),
        yours("your-chrome-edit", one[0], Edit, EVERY, false),
        yours("your-chrome-full", one[0], Full, SITE, false),
        yours(
            "your-chrome-edit-chat",
            "https://app.slack.com",
            Edit,
            SITE,
            false,
        ),
        yours(
            "your-chrome-full-chat",
            "https://app.slack.com",
            Full,
            SITE,
            false,
        ),
        yours("your-chrome-edit-more", one[0], Edit, SITE, true),
        yours("your-chrome-full-more", one[0], Full, EVERY, true),
        yours(
            "your-chrome-exact",
            "http://localhost:3000",
            Browse,
            SITE,
            false,
        ),
    ]
}
