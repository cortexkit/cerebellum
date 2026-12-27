use serde_json::{json, Value};

use crate::agent_grants::{AgentGrant, BrowserTarget, GrantSubject};
use crate::authorization::{HazardClass, COMPOSE, MUTATE_DURABLE, MUTATE_REVERSIBLE, OBSERVE};
use crate::consent_card::words::{
    Form, Forms, Name, PermissionAccess, Phrase, Said, SiteReach, WhichBrowser,
};
use crate::website_access::WebsiteAccessOffer;
use crate::website_grants::website_offer::exact_site_label;

const MAX_ROW_WORDS_BYTES: usize = 1024;
const MAX_LIST_BYTES: usize = 1024 * 1024;

pub(super) fn with_labels(mut row: Value, subject: Said, scope: Said) -> Value {
    row["subject_label"] = json!(subject);
    row["scope_label"] = json!(scope);
    if let (Some(subject), Some(scope)) = (subject.sent(), scope.sent()) {
        row["words"] = json!({"subject_label": subject, "scope_label": scope});
    }
    row
}

/// A paused row grants nothing until all removals arrive. It still needs to be listed
/// so the person can remove it.
pub(super) fn note_paused(row: &mut Value, paused: bool) {
    if paused {
        let problem = Said::from(Phrase::PermissionCatchingUp);
        row["problem"] = json!({"reason": "catching_up", "text": problem});
        match (row.get_mut("words"), problem.sent()) {
            (Some(words), Some(problem)) => words["problem"] = problem,
            (Some(_), None) => drop(row.as_object_mut().unwrap().remove("words")),
            (None, _) => (),
        }
    }
}

pub(super) fn list_reply(mut grants: Vec<Value>, incomplete: bool) -> Value {
    let mut has_words = false;
    for row in &mut grants {
        if let Some(words) = row.get("words") {
            if words.to_string().len() > MAX_ROW_WORDS_BYTES {
                row.as_object_mut().unwrap().remove("words");
            } else {
                has_words = true;
            }
        }
    }
    grants.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
    let mut reply = json!({"grants": grants});
    if incomplete {
        reply["incomplete"] = json!(true);
    }
    if has_words && reply.to_string().len() > MAX_LIST_BYTES {
        for row in reply["grants"].as_array_mut().unwrap() {
            row.as_object_mut().unwrap().remove("words");
        }
    }
    reply
}

pub(super) fn website_labels(row: &AgentGrant) -> (&'static str, Said, Said) {
    let browser = match row.browser_target {
        Some(BrowserTarget::UserBrowser) => WhichBrowser::Yours,
        _ => WhichBrowser::Own,
    };
    let access = browser_access(row);
    let (scope, heading, where_it_counts) = match &row.subject {
        GrantSubject::Origin(origin) => {
            let site = Name::new(exact_site_label(origin));
            (
                "site",
                Phrase::WebsitePermission {
                    site: site.clone(),
                    reach: SiteReach::Exact,
                    access,
                },
                Phrase::SiteWithoutSubdomainsInBrowser { site, browser },
            )
        }
        GrantSubject::Domain(domain) => {
            let site = Name::new(domain.clone());
            (
                "site",
                Phrase::WebsitePermission {
                    site: site.clone(),
                    reach: SiteReach::WithSubdomains,
                    access,
                },
                Phrase::SiteWithSubdomainsInBrowser { site, browser },
            )
        }
        GrantSubject::AllSites => (
            "all_sites",
            Phrase::AllPublicWebsitesPermission { access },
            Phrase::AllPublicWebsitesInBrowser { browser },
        ),
        _ => unreachable!("a website permission names a site or all public sites"),
    };
    let subject = if browser == WhichBrowser::Yours {
        Said::dots([heading.into(), Phrase::YourChrome.into()])
    } else {
        heading.into()
    };

    let mut line = vec![where_it_counts.into()];
    let forms = HazardClass::ALL
        .iter()
        .filter(|hazard| row.hazards.contains(hazard))
        .map(|hazard| match hazard {
            HazardClass::CredentialFormSubmit => Form::SignIn,
            HazardClass::FinancialFormSubmit => Form::Payment,
            HazardClass::UnverifiedFormContents => Form::Unchecked,
        })
        .collect();
    if let Some(forms) = Forms::any(forms) {
        line.push(Phrase::MaySubmitForms { forms }.into());
    }
    if matches!(row.subject, GrantSubject::Domain(_)) {
        line.push(Phrase::OnlyOverHttps.into());
    }
    if row.expires_at_ms.is_some() {
        line.push(Phrase::EndsEarlyAfterARestart.into());
    }
    (scope, subject, Said::sentences(line))
}

fn browser_access(row: &AgentGrant) -> PermissionAccess {
    // Older rows can allow less than a modern approval with the same ceiling.
    match (row.max_level, row.hazards.is_empty()) {
        (COMPOSE, true) => PermissionAccess::Browse,
        (MUTATE_REVERSIBLE, true) => PermissionAccess::Edit,
        (MUTATE_DURABLE, false)
            if !matches!(row.subject, GrantSubject::AllSites)
                && WebsiteAccessOffer::Full
                    .hazards()
                    .iter()
                    .all(|hazard| row.hazards.contains(hazard)) =>
        {
            PermissionAccess::Full
        }
        (OBSERVE, true) => PermissionAccess::ReadOnly,
        (OBSERVE, false) => PermissionAccess::Read,
        (COMPOSE, false) => PermissionAccess::ReadAndClick,
        (MUTATE_REVERSIBLE, false) => PermissionAccess::ReadAndType,
        // The store rejects ceilings above the lasting-changes level.
        _ => PermissionAccess::ReadAndChange,
    }
}
