//! Unknown peer capabilities must never make an older Cingulate reject a card.

pub(crate) const CATALOG_DEADLINE: std::time::Duration = std::time::Duration::from_secs(5);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CingulateFeatures {
    pub option_group: bool,
    /// Cingulate 0.7.1 understands this marker; older versions reject it.
    pub single_use: bool,
    /// Older servers require a deadline and reject execution reason codes.
    /// Only an advertised capability permits either new wire shape.
    pub no_expiry: bool,
    /// Dedicated vault-backed approvals; a generic consent answer is not a grant.
    pub secret_use_approval: bool,
    /// The requester can attach pick sections to a consent card.
    pub card_picks: bool,
    /// The card's pick options can describe parents and children.
    pub card_pick_layers: bool,
    /// The requester can require the person's device check on a consent card.
    pub card_presence: bool,
    /// The receiving service enforces Send-once choices on complete temporary previews.
    pub transient_preview_once: bool,
    /// One choice of a consent card can require the person's device check by
    /// itself. A service that doesn't know this would accept the choice
    /// without the check.
    pub option_presence: bool,
    /// Approvals sends a direct `permissions.revoke` of a "Don't allow" row
    /// only after the person passed its device check.
    pub deny_revoke_check: bool,
    /// Answers report the local, suspend-inclusive uptime at first acceptance.
    pub answer_uptime: bool,
    /// The person decides in Approvals whether everyday cards ask for the
    /// device check. Older versions refuse the `everyday` marker.
    pub card_check_setting: bool,
    /// The Permissions page can lift a "Don't allow" that counts on several
    /// computers. Without it such a row must not be listed.
    pub permissions_sign: bool,
    /// A choice of a consent card can carry a permission that the person's
    /// device signs. Older versions refuse such a card.
    pub option_grant: bool,
    /// Our module can read the answers to all of its cards on a route of its own,
    /// without the session that asked.
    pub own_cards: bool,
    /// `None` when Approvals has no entry, not when it has an older entry.
    pub history_removals: Option<bool>,
    /// `None` when Approvals' declaration is unavailable; keep pending reports.
    pub history_given: Option<bool>,
    /// A card can carry the facts of its texts beside the English, from which the
    /// apps make the sentences in the person's language.
    pub card_words: bool,
}

impl CingulateFeatures {
    /// Whether an everyday card must carry our own demand for the device
    /// check. Our older setting (`/approvals/device_check`) counts only while
    /// the approval service has no such setting itself. A card that carried
    /// both would ask for the check even after the person switched it off
    /// there.
    pub(crate) fn own_device_check(self, setting: bool) -> bool {
        setting && !self.card_check_setting
    }
}

pub(crate) fn negotiated(reported: Option<CingulateFeatures>) -> CingulateFeatures {
    reported.unwrap_or_default()
}

#[cfg(test)]
pub(crate) fn test_answer_uptime() -> Option<CingulateFeatures> {
    Some(CingulateFeatures {
        answer_uptime: true,
        history_removals: Some(false),
        history_given: Some(false),
        ..Default::default()
    })
}

pub(crate) fn from_catalog(body: &[u8]) -> Option<CingulateFeatures> {
    let subc_control::ClientControlResponse::CatalogList { modules, .. } =
        serde_json::from_slice(body).ok()?
    else {
        return None;
    };
    let provides = |capability: &str| provides(&modules, "cingulate", capability);
    let history = |capability| {
        modules
            .iter()
            .any(|entry| entry.module_id == "cingulate")
            .then(|| provides(capability))
    };
    Some(CingulateFeatures {
        option_group: provides("consent-option-group/v1"),
        single_use: provides("consent-single-use/v1"),
        no_expiry: provides("consent-no-expiry/v1"),
        secret_use_approval: provides("secret-use-approval/v1"),
        card_picks: provides("consent-card-picks/v1"),
        card_pick_layers: provides("card-pick-layers/v1"),
        card_presence: provides("card-presence/v1"),
        transient_preview_once: provides("transient-preview-once/v1"),
        option_presence: provides("option-presence/v1"),
        deny_revoke_check: provides("deny-revoke-check/v1"),
        answer_uptime: provides("answer-uptime/v1"),
        card_check_setting: provides("card-check-setting/v1"),
        permissions_sign: provides("permissions-sign/v1"),
        option_grant: provides("option-grant/v1"),
        own_cards: provides("consent-own-cards/v1"),
        history_removals: history("history-removals/v1"),
        history_given: history("history-given/v1"),
        card_words: provides("card-words/v1"),
    })
}

/// Whether this module's own catalog entry names exactly this capability.
fn provides(modules: &[subc_control::CatalogEntry], module_id: &str, capability: &str) -> bool {
    modules
        .iter()
        .filter(|module| module.module_id == module_id)
        .filter_map(|module| module.capabilities.as_ref())
        .any(|capabilities| capabilities.provides.iter().any(|name| name == capability))
}

pub(crate) async fn discover(stream: &mut tokio::net::TcpStream) -> Option<CingulateFeatures> {
    // Each route opening reads Cingulate's catalog on its connection.
    // A missing declaration or an error is not cached across routes.
    from_catalog(&read_entry(stream, "cingulate").await?)
}

/// Read this running module's declaration once for all the requested capabilities.
/// If the entry can't be read, none of them count as advertised.
pub(crate) async fn module_provides<const N: usize>(
    connection_file: &std::path::Path,
    module_id: &str,
    capabilities: [&str; N],
) -> [bool; N] {
    read_module_provides(connection_file, module_id, capabilities)
        .await
        .unwrap_or([false; N])
}

/// Distinguish an unavailable declaration from one that lacks a capability.
pub(crate) async fn read_module_provides<const N: usize>(
    connection_file: &std::path::Path,
    module_id: &str,
    capabilities: [&str; N],
) -> Option<[bool; N]> {
    let mut stream = super::route::connect_for_catalog(connection_file).await?;
    let body = read_entry(&mut stream, module_id).await?;
    let subc_control::ClientControlResponse::CatalogList { modules, .. } =
        serde_json::from_slice(&body).ok()?
    else {
        return None;
    };
    modules
        .iter()
        .any(|entry| entry.module_id == module_id)
        .then(|| capabilities.map(|capability| provides(&modules, module_id, capability)))
}

/// The body of the daemon's answer to `catalog.list` for one module.
async fn read_entry(stream: &mut tokio::net::TcpStream, module_id: &str) -> Option<Vec<u8>> {
    use subc_protocol::{Frame, FrameType};
    use subc_transport::{read_frame, write_frame};
    tokio::time::timeout(CATALOG_DEADLINE, async {
        let request = subc_control::ClientControlRequest::CatalogList {
            module_id: Some(module_id.into()),
        };
        let frame = Frame::build(
            FrameType::Request,
            crate::control_flags(),
            0,
            0,
            2,
            serde_json::to_vec(&request).ok()?,
        )
        .ok()?;
        write_frame(stream, &frame).await.ok()?;
        loop {
            let reply = read_frame(stream).await.ok()??;
            if reply.header.channel == 0 && reply.header.corr == 2 {
                return (reply.header.ty == FrameType::Response).then_some(reply.body);
            }
        }
    })
    .await
    .ok()
    .flatten()
}

impl super::card::CardDetails {
    pub(crate) fn for_features(mut self, features: CingulateFeatures) -> Self {
        if self.kind == super::card::CardKind::SecretUse {
            // Leave dedicated filings unchanged: generic expiry, single-use,
            // and option-group transformations are not part of their contract.
            return self;
        }
        let single_use = features.single_use
            && matches!(
                self.kind,
                super::card::CardKind::LoginCapture | super::card::CardKind::LoginImport
            );
        let params = self.params.as_object_mut().expect("mapped card params");
        if let Some(setting) = self.everyday {
            if features.card_check_setting {
                params.insert("everyday".into(), serde_json::Value::Bool(true));
            } else if features.own_device_check(setting) {
                params.insert("require_presence".into(), serde_json::Value::Bool(true));
            }
        }
        // An ability offer expires even on peers that accept cards with no deadline.
        if features.no_expiry && self.kind != super::card::CardKind::AbilityTurnOn {
            params.remove("expires_in_ms");
        }
        if single_use {
            params.insert("single_use".into(), serde_json::Value::Bool(true));
        } else {
            // Cingulate rejects this field on older versions and on other card kinds.
            params.remove("single_use");
        }
        if !features.option_group {
            let options = params
                .get_mut("options")
                .expect("mapped card options")
                .as_array_mut()
                .expect("mapped card options");
            options.retain(|option| option["group"] != "danger");
            self.grant_ids
                .retain(|id| options.iter().any(|option| option["id"] == *id));
            self.next_steps
                .retain(|id, _| options.iter().any(|option| option["id"] == *id));
            // The facts must cover the texts on the card and no others.
            let texts = self
                .words
                .as_mut()
                .and_then(|words| words.get_mut("options"));
            if let Some(texts) = texts.and_then(serde_json::Value::as_object_mut) {
                texts.retain(|id, _| options.iter().any(|option| option["id"] == *id));
            }
        }
        if let Some(words) = self.words.take().filter(|_| features.card_words) {
            params.insert("words".into(), words);
        }
        self
    }
}

#[cfg(test)]
mod tests {
    use super::from_catalog;
    use subc_control::{CatalogEntry, ClientControlResponse};
    use subc_protocol::manifest::CapabilityDeclarations;

    fn catalog(module_id: &str, provides: &[&str]) -> Vec<u8> {
        let entry = CatalogEntry::new(module_id, vec![], vec![]).with_capabilities(Some(
            CapabilityDeclarations {
                provides: provides.iter().map(|name| (*name).into()).collect(),
                requires: vec![],
                must_never_reach: vec![],
            },
        ));
        serde_json::to_vec(&ClientControlResponse::CatalogList {
            generation: 1,
            modules: vec![entry],
            subc_ops: vec![],
        })
        .unwrap()
    }

    #[test]
    fn history_removals_distinguishes_an_old_approvals_from_no_approvals() {
        let read = |module, names: &[&str]| {
            from_catalog(&catalog(module, names))
                .unwrap()
                .history_removals
        };
        assert_eq!(read("cingulate", &["history-removals/v1"]), Some(true));
        assert_eq!(read("cingulate", &["history-removals/v10"]), Some(false));
        assert_eq!(read("cingulate", &[]), Some(false));
        assert_eq!(read("unrelated", &["history-removals/v1"]), None);
    }

    #[test]
    fn history_given_requires_its_own_exact_approvals_declaration() {
        let read = |module, names: &[&str]| from_catalog(&catalog(module, names)).unwrap();
        let given = read("cingulate", &["history-given/v1"]);
        assert_eq!(given.history_given, Some(true));
        assert_eq!(given.history_removals, Some(false));
        let old = read("cingulate", &["history-removals/v1", "history-given/v10"]);
        assert_eq!(old.history_given, Some(false));
        assert_eq!(old.history_removals, Some(true));
        assert_eq!(read("unrelated", &["history-given/v1"]).history_given, None);
        assert!(from_catalog(b"no reply").is_none());
    }

    #[test]
    fn card_pick_layers_requires_the_exact_approvals_declaration() {
        let read = |module: &str, provides: &[&str]| {
            from_catalog(&catalog(module, provides))
                .unwrap()
                .card_pick_layers
        };
        assert!(read("cingulate", &["card-pick-layers/v1"]));
        assert!(!read("cingulate", &["consent-card-picks/v1"]));
        assert!(!read("cingulate", &["card-pick-layers/v10"]));
        assert!(!read("unrelated", &["card-pick-layers/v1"]));
    }

    #[test]
    fn only_cingulate_advertising_exactly_v1_decides_on_everyday_cards() {
        let read = |module: &str, provides: &[&str]| {
            from_catalog(&catalog(module, provides))
                .unwrap()
                .card_check_setting
        };
        assert!(read("cingulate", &["other/v1", "card-check-setting/v1"]));
        assert!(!read("cingulate", &["card-check-setting/v10"]));
        assert!(!read("cingulate", &["card-check-setting/v2"]));
        assert!(!read("cingulate", &["card-presence/v1"]));
        assert!(!read("unrelated", &["card-check-setting/v1"]));
    }

    #[test]
    fn only_cingulate_advertising_exactly_v1_takes_a_permission_behind_a_choice() {
        let read = |module: &str, provides: &[&str]| {
            from_catalog(&catalog(module, provides))
                .unwrap()
                .option_grant
        };
        assert!(read("cingulate", &["other/v1", "option-grant/v1"]));
        assert!(!read("cingulate", &["option-grant/v10"]));
        assert!(!read("cingulate", &["option-presence/v1"]));
        assert!(!read("unrelated", &["option-grant/v1"]));
    }

    #[test]
    fn only_cingulate_advertising_exactly_v1_shows_the_module_its_own_cards() {
        let read = |module: &str, provides: &[&str]| {
            from_catalog(&catalog(module, provides)).unwrap().own_cards
        };
        assert!(read("cingulate", &["other/v1", "consent-own-cards/v1"]));
        assert!(!read("cingulate", &["consent-own-cards/v10"]));
        assert!(!read("cingulate", &[]));
        assert!(!read("unrelated", &["consent-own-cards/v1"]));
    }

    #[test]
    fn only_cingulate_advertising_exactly_v1_takes_the_facts_of_a_cards_texts() {
        let read = |module: &str, provides: &[&str]| {
            from_catalog(&catalog(module, provides)).unwrap().card_words
        };
        assert!(read("cingulate", &["other/v1", "card-words/v1"]));
        assert!(!read("cingulate", &["card-words/v10"]));
        assert!(!read("cingulate", &["consent-card-picks/v1"]));
        assert!(!read("unrelated", &["card-words/v1"]));
    }

    #[test]
    fn only_cingulate_advertising_exactly_v1_sets_the_deny_revoke_check() {
        let read = |module: &str, provides: &[&str]| {
            from_catalog(&catalog(module, provides))
                .unwrap()
                .deny_revoke_check
        };
        assert!(read("cingulate", &["deny-revoke-check/v1"]));
        assert!(!read("cingulate", &["deny-revoke-check/v10"]));
        assert!(!read("cingulate", &[]));
        assert!(!read("unrelated", &["deny-revoke-check/v1"]));
        assert_eq!(from_catalog(b"{}"), None);
    }
}
