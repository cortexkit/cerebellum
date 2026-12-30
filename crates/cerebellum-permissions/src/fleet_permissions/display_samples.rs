//! Fixed shared permissions for the examples on the Permissions page. These
//! rows are for display only. They are never published to a store.

use crate::agent_grants::shared_rows::{self, RecordOf, SharedRow, SharedTerms};
use crate::agent_grants::GrantSubject;
use crate::authorization::{Severity, COMPOSE};
use crate::email_rules::shared::{self, SharedAllow, SharedDeny};
use crate::email_rules::RecipientScope;

const MACHINE: &str = "fixture-machine";
pub(crate) const AGENT: &str = "agent-alf";
const COMPUTER: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const OTHER: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const SITE: &str = "github.com";
const FROM: &str = "me@example.com";
pub(crate) const TO: &str = "anna@example.com";
pub(crate) const DOMAIN: &str = "example.com";
pub(crate) const AT: u64 = 1_000_000;

fn record_of(number: u64, row_key: String) -> RecordOf {
    RecordOf {
        grant_id: format!("{number:032x}"),
        record_digest: format!("{number:064x}"),
        row_key,
        computers: vec![COMPUTER.into(), OTHER.into()],
    }
}

pub fn sites() -> [SharedRow; 3] {
    fn shared_site(number: u64, paused: bool) -> SharedRow {
        let record = record_of(
            number,
            format!("agent:{AGENT}|ability:browser|website:domain:{SITE}"),
        );
        SharedRow::new(
            MACHINE,
            SharedTerms {
                index: 0,
                agent_id: AGENT.into(),
                subject: GrantSubject::Domain(SITE.into()),
                severity: Severity::new(COMPOSE, false, false),
                hazards: &[],
                granted_at_ms: AT,
            },
            record,
            paused,
        )
        .unwrap()
    }
    [
        shared_site(1, false),
        shared_site(2, true),
        shared_site(3, false),
    ]
}

pub fn mail() -> (Vec<SharedAllow>, Vec<SharedDeny>) {
    let exact = format!("exact:{TO}");
    let domain = format!("domain:{DOMAIN}");
    let keys = [exact.as_str(), domain.as_str(), "anyone"];
    let allows = keys.into_iter().zip([
        RecipientScope::Exact { value: TO.into() },
        RecipientScope::Domain {
            value: DOMAIN.into(),
        },
        RecipientScope::Anyone {},
    ]);
    let allowed = (10..)
        .zip(allows)
        .map(|(number, (key, recipients))| {
            let record = record_of(
                number,
                format!("agent:{AGENT}|connection:apple-mail:{FROM}|email:{key}"),
            );
            SharedAllow {
                id: shared_rows::row_id(&record.grant_id, 0),
                agent_id: AGENT.into(),
                sender: FROM.into(),
                recipients,
                granted_at_ms: AT,
                record,
                paused: number == 12,
            }
        })
        .collect();
    (allowed, shared::display_denials())
}
