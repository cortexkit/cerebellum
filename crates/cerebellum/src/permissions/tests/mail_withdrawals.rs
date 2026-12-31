//! Email rules in the list, and their removal while Mail still has an email that they let
//! go. The replies are recorded for the apps.

use super::*;
use crate::email_rules::{Add, ComputerId, Effect, RecipientScope, ReviewedAccount, Rule};
use crate::test_support::mail_vectors::{self, ACCOUNT, MESSAGE, SCOPE};

const AGENT: &str = "settings-agent";
const SELF_ID: &str = "11111111111111111111111111111111";

fn exchange(method: &str, params: &Value, response: &Value) -> Value {
    json!({"request":{"method":method,"params":params},"response":response})
}

/// The one row of a list or a reply, with a fixed id and time.
fn normalize(row: &mut Value, number: u64) {
    row["id"] = json!(format!("email_rule_{number:032x}"));
    row["granted_at_ms"] = json!(999_999 + number);
}

async fn allow(planes: &Planes, account: &str, address: &str, to: &str) -> Rule {
    let add = Add {
        agent_id: AGENT,
        computer: &ComputerId::from_connected_devices_self(SELF_ID.into()).unwrap(),
        accounts: &[ReviewedAccount {
            mail_account_id: account.into(),
            addresses: vec![address.into()],
        }],
        recipients: &RecipientScope::parse("exact", Some(to)).unwrap(),
        effect: Effect::Allow,
    };
    let rules = &planes.management.abilities.email_rules;
    rules.add(add, || true).await.unwrap().remove(0)
}

async fn list(planes: &Planes, params: &Value) -> Value {
    call(planes, aggregator(), LIST, params.clone()).await.1
}

#[tokio::test]
async fn apple_mail_management_recordings_use_real_provider_rows() {
    let journal = cortexkit_test_support::ScratchDir::new("apple-mail-recording");
    let path = journal.join("email-rules.json");
    let mut planes = crate::isolated_test_planes(&Arc::new(crate::HealthState::new()));
    Arc::get_mut(&mut planes.management)
        .unwrap()
        .abilities
        .email_rules = Arc::new(crate::email_rules::Store::isolated_disk(path.clone()));
    let saved = [
        allow(&planes, "mail-1", "Personal@example.test", SCOPE).await,
        allow(&planes, "mail-2", "Work@example.test", SCOPE).await,
    ];
    let agent = json!({"agent_id":AGENT});
    let mut listed = list(&planes, &agent).await;

    let disk = std::fs::read(path).unwrap();
    // The scan below finds what is there: the recipient is in both.
    assert!(std::str::from_utf8(&disk).unwrap().contains(SCOPE));
    assert!(listed.to_string().contains(SCOPE));
    for (surface, bytes) in [
        ("email rules file", disk),
        ("permissions reply", serde_json::to_vec(&listed).unwrap()),
    ] {
        mail_vectors::excludes(surface, &bytes, MESSAGE);
        mail_vectors::excludes(surface, &bytes, ACCOUNT);
    }

    let grants = listed["grants"].as_array_mut().unwrap();
    assert_eq!(grants.len(), 2);
    grants.sort_by_key(|row| row["email_scope"]["account"]["mail_account_id"].to_string());
    for (number, (rule, row)) in (1..).zip(saved.iter().zip(grants)) {
        mail_vectors::assert_email_scope_matches_provider_shape(&row["email_scope"]);
        assert_eq!(row["id"], rule.rule_id);
        assert_eq!(row["granted_at_ms"], rule.created_at);
        normalize(row, number);
    }
    mail_vectors::recording(
        "management.json",
        &json!({LIST: exchange(LIST, &agent, &listed)}),
    );
}

#[cfg(app_commands_reviewed)]
mod outstanding {
    use std::time::Duration;

    use subc_protocol::peer::OperatorApp;

    use super::*;
    use crate::email_rules::matching::SendHandoff;
    use crate::mail_handoffs::{Signal, Token};
    use crate::management_dispatch::ability_access;
    use crate::test_support::cause_samples;

    const REVOKED: &str = "email_rule_00000000000000000000000000000001";

    struct Setup {
        planes: Planes,
    }

    impl Setup {
        fn new() -> Self {
            Self {
                planes: crate::isolated_test_planes(&Arc::new(crate::HealthState::new())),
            }
        }

        async fn allow(&self) -> Rule {
            allow(&self.planes, "a", "Alias@example.org", "right@example.net").await
        }

        async fn rows(&self) -> Vec<Rule> {
            let rules = &self.planes.management.abilities.email_rules;
            rules.list(Some(AGENT)).await.unwrap()
        }

        /// Keep one Send outstanding, as if its Apple Event call never returned.
        fn outstanding_send(&self, rule: &Rule, allows: &[&str]) -> Token {
            self.planes
                .management
                .abilities
                .email_rules
                .handoffs
                .register(
                    AGENT,
                    Signal::default(),
                    Some(SendHandoff::for_test(rule, allows)),
                )
        }

        async fn revoke_rule(&self, id: &str) -> Value {
            operator_revoke_response(&self.planes, id).await
        }

        /// What the settings of the desktop app get, without the causes, which the
        /// recorded samples check.
        async fn settings(&self, method: &str, params: &Value) -> Value {
            cause_samples::without_causes(self.whole_settings(method, params).await)
        }

        async fn whole_settings(&self, method: &str, params: &Value) -> Value {
            let mut desktop = facts(Principal::Direct);
            desktop.operator_app = Some(OperatorApp::new("alfonso-desktop", 42));
            call(&self.planes, desktop, method, params.clone()).await.1
        }
    }

    fn unconfirmed() -> Value {
        json!({
            "outcome":"save_unconfirmed",
            "message":"Access is off. Apple Mail may still finish an email or draft that was already handed to it."
        })
    }

    fn unconfirmed_rule_removal() -> Value {
        json!({
            "outcome":"save_unconfirmed",
            "message":"The permission is revoked. Apple Mail may still finish an email or draft that was already handed to it."
        })
    }

    /// End an outstanding Send by timing out, well before the wait for it would.
    async fn until_timeout(call: impl std::future::Future<Output = Value>, send: Token) -> Value {
        let (response, ()) = tokio::join!(call, async {
            tokio::time::sleep(Duration::from_millis(300)).await;
            send.timed_out();
        });
        response
    }

    #[tokio::test(start_paused = true)]
    async fn withdrawals_are_unconfirmed_while_a_mail_call_is_outstanding() {
        let f = Setup::new();
        let rule = f.allow().await;
        let outstanding = f.outstanding_send(&rule, &[&rule.rule_id]);
        let of_rule = json!({"id": rule.rule_id});
        let (_, removed) = call(&f.planes, aggregator(), REVOKE, of_rule).await;
        let name = "permissions.revoke.save_unconfirmed";
        cause_samples::sample(name, FrameType::Response, &removed);
        let removed = cause_samples::without_causes(removed);
        assert_eq!(removed, unconfirmed_rule_removal());
        assert!(f.rows().await.is_empty(), "the withdrawal was not saved");
        // Asking again does not turn the outstanding call into a confirmation.
        assert_eq!(
            f.revoke_rule(&rule.rule_id).await,
            unconfirmed_rule_removal()
        );
        drop(outstanding);
        assert_eq!(
            f.revoke_rule(&rule.rule_id).await,
            json!({"outcome":"not_found"})
        );

        let _outstanding = f.outstanding_send(&rule, &[]);
        let params = json!({"agent_id":AGENT,"ability":crate::ability::MAIL_DRAFTS});
        let off = f.whole_settings(ability_access::REVOKE, &params).await;
        let name = "ability_access.revoke.save_unconfirmed";
        cause_samples::sample(name, FrameType::Response, &off);
        let off = cause_samples::without_causes(off);
        assert_eq!(off, unconfirmed());
        mail_vectors::recording(
            "withdrawals-unconfirmed.json",
            &json!([
                exchange(REVOKE, &json!({"id":REVOKED}), &removed),
                exchange(ability_access::REVOKE, &params, &off),
            ]),
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_change_that_waited_on_a_timed_out_mail_call_is_unconfirmed_once() {
        let f = Setup::new();
        let rule = f.allow().await;
        let send = f.outstanding_send(&rule, &[&rule.rule_id]);
        let removed = until_timeout(f.revoke_rule(&rule.rule_id), send).await;
        assert_eq!(removed, unconfirmed_rule_removal());
        let removed_again = f.revoke_rule(&rule.rule_id).await;
        assert_eq!(removed_again, json!({"outcome":"not_found"}));

        let send = f.outstanding_send(&rule, &[]);
        let params = json!({"agent_id":AGENT,"ability":crate::ability::MAIL_DRAFTS});
        let waited = until_timeout(f.settings(ability_access::REVOKE, &params), send).await;
        assert_eq!(waited, unconfirmed());
        let repeated = f.settings(ability_access::REVOKE, &params).await;
        assert_eq!(repeated, json!({"result":{"state":"none"}}));

        let rule_params = json!({"id":REVOKED});
        mail_vectors::recording(
            "withdrawal-timed-out.json",
            &json!([
                exchange(REVOKE, &rule_params, &removed),
                exchange(REVOKE, &rule_params, &removed_again),
                exchange(ability_access::REVOKE, &params, &waited),
                exchange(ability_access::REVOKE, &params, &repeated),
            ]),
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_removed_rule_stays_listed_until_the_sends_it_allowed_have_returned() {
        let f = Setup::new();
        let rule = f.allow().await;
        let params = json!({"agent_id":AGENT});
        let before = list(&f.planes, &params).await;
        assert_eq!(before["grants"].as_array().unwrap().len(), 1);
        let ids = [rule.rule_id.as_str()];
        let sends = [
            f.outstanding_send(&rule, &ids),
            f.outstanding_send(&rule, &ids),
        ];
        assert_eq!(
            f.revoke_rule(&rule.rule_id).await,
            unconfirmed_rule_removal()
        );
        assert!(f.rows().await.is_empty(), "the rule can still allow a send");
        let during = list(&f.planes, &params).await;
        assert_eq!(during.to_string(), before.to_string());
        let nobody = json!({"grants":[]});
        let other = list(&f.planes, &json!({"agent_id":"another-fonso"})).await;
        assert_eq!(other, nobody);

        // The same rule saved again is a new one, listed beside the old one.
        let again = f.allow().await;
        let listed = |list: &Value| -> std::collections::BTreeSet<String> {
            let rows = list["grants"].as_array().unwrap();
            rows.iter()
                .map(|row| row["id"].as_str().unwrap().to_owned())
                .collect()
        };
        let both = [rule.rule_id.clone(), again.rule_id.clone()];
        assert_eq!(listed(&list(&f.planes, &params).await), both.clone().into());
        let [first, second] = sends;
        drop(first);
        assert_eq!(listed(&list(&f.planes, &params).await), both.into());
        second.timed_out();
        let ended = list(&f.planes, &params).await;
        assert_eq!(listed(&ended), [again.rule_id.clone()].into());
        assert_eq!(
            f.revoke_rule(&again.rule_id).await,
            json!({"outcome":"revoked"})
        );
        let after = list(&f.planes, &params).await;
        assert_eq!(after, nobody);

        let mut during = during;
        normalize(&mut during["grants"][0], 1);
        mail_vectors::recording(
            "rule-removal-list.json",
            &json!([
                exchange(LIST, &params, &during),
                exchange(LIST, &params, &after),
            ]),
        );
    }

    /// Approvals calls `permissions.revoke` and publishes the same revoke as an
    /// event, and either can arrive first.
    #[tokio::test(start_paused = true)]
    async fn a_direct_revoke_and_its_feed_event_give_one_confirmation_once_the_call_has_ended() {
        use crate::module_runtime::revokes::mail_test_feed::deliver;

        for direct_first in [true, false] {
            let f = Setup::new();
            let rule = f.allow().await;
            let id = rule.rule_id.as_str();
            let params = json!({"agent_id":AGENT});
            let before = list(&f.planes, &params).await;
            let outstanding = f.outstanding_send(&rule, &[id]);

            if direct_first {
                assert_eq!(f.revoke_rule(id).await, unconfirmed_rule_removal());
                assert_eq!(list(&f.planes, &params).await, before);
                // The event finds the rule gone, which confirms nothing.
                assert_eq!(deliver(&f.planes, id).await, None);
            } else {
                assert_eq!(deliver(&f.planes, id).await, None);
                assert_eq!(list(&f.planes, &params).await, before);
            }
            assert_eq!(f.revoke_rule(id).await, unconfirmed_rule_removal());
            assert_eq!(list(&f.planes, &params).await, before);

            // The event is delivered again and is waiting when the call ends.
            let ended = std::cell::Cell::new(false);
            let (confirmation, ()) = tokio::join!(
                async {
                    let confirmation = deliver(&f.planes, id).await;
                    assert!(ended.get(), "confirmed over an outstanding Send");
                    confirmation.expect("the call has ended")
                },
                async {
                    tokio::time::sleep(Duration::from_millis(300)).await;
                    assert_eq!(list(&f.planes, &params).await, before);
                    ended.set(true);
                    drop(outstanding);
                }
            );
            assert_eq!(confirmation["outcome"], "revoked", "{direct_first}");
            assert_eq!(confirmation["revoke_id"], "mail-fixture-revoke");
            assert_eq!(confirmation["grant_id"], id);
            assert_eq!(list(&f.planes, &params).await, json!({"grants":[]}));
            assert_eq!(f.revoke_rule(id).await, json!({"outcome":"not_found"}));
            assert_eq!(
                revoke_without_device_check(&f.planes, id, Some(rule.created_at))
                    .await
                    .unwrap(),
                (RevokeOutcome::Revoked, false)
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn the_ability_list_marks_an_unconfirmed_mail_withdrawal_until_the_call_returns() {
        let mut f = Setup::new();
        // Mail is listed only on macOS. The recording is the same on every host.
        Arc::get_mut(&mut f.planes.management)
            .unwrap()
            .abilities
            .abilities
            .pretend(cerebellum_ability::Platform::MacOs);
        let rule = f.allow().await;
        let outstanding = f.outstanding_send(&rule, &[&rule.rule_id]);
        let params = json!({"agent_id":AGENT,"ability":crate::ability::MAIL_DRAFTS});
        let off = f.settings(ability_access::REVOKE, &params).await;
        assert_eq!(off, unconfirmed());
        let params = json!({"agent_id":AGENT});
        let during = f.whole_settings(ability_access::LIST, &params).await;
        let of = json!({"agent_id":AGENT,"ability":crate::ability::MAIL_DRAFTS});
        let get = f.whole_settings(ability_access::GET, &of).await;
        drop(outstanding);
        let after = f.settings(ability_access::LIST, &params).await;
        // The recording covers Mail Drafts, not the other reviewed abilities.
        let [during, after] = [during, after].map(|mut list| {
            // The recording is older than this report on the whole of Mail.
            let result = list["result"].as_object_mut().unwrap();
            result.remove("apple_mail_access");
            let abilities = list["result"]["abilities"].as_array_mut().unwrap();
            abilities.retain(|row| {
                row["ability"] != cerebellum_ability::package::MAIL_ADDRESS
                    && row["ability"] != cerebellum_ability::package::PHOTOSHOP_EXPORT
                    && row["ability"] != "@cortexkit/ability-notes"
            });
            // A build that may change calendars, contacts and reminders lists more.
            for row in abilities {
                let operations = row["operations"].as_array_mut().unwrap();
                operations.retain(|name| {
                    let name = name.as_str().unwrap();
                    ![".create", ".edit", ".delete", ".complete", ".reopen"]
                        .iter()
                        .any(|change| name.ends_with(change))
                });
            }
            list
        });
        for (name, reply) in [("list", &during), ("get", &get)] {
            let name = format!("ability_access.{name}.withdrawal");
            cause_samples::sample(&name, FrameType::Response, reply);
        }
        let during = cause_samples::without_causes(during);
        mail_vectors::recording(
            "withdrawal-list.json",
            &json!([
                exchange(ability_access::LIST, &params, &during),
                exchange(ability_access::LIST, &params, &after),
            ]),
        );
        assert!(during.to_string().contains(r#""withdrawal":"unconfirmed""#));
        assert!(!after.to_string().contains("withdrawal"));
    }
}
