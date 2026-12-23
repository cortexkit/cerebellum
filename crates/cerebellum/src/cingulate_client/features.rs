//! Unknown peer capabilities must never make an older Cingulate reject a card.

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
}

pub(crate) fn negotiated(reported: Option<CingulateFeatures>) -> CingulateFeatures {
    reported.unwrap_or_default()
}

#[cfg(test)]
pub(crate) fn test_answer_uptime() -> Option<CingulateFeatures> {
    Some(CingulateFeatures {
        answer_uptime: true,
        ..Default::default()
    })
}

pub(crate) fn from_catalog(body: &[u8]) -> Option<CingulateFeatures> {
    let subc_control::ClientControlResponse::CatalogList { modules, .. } =
        serde_json::from_slice(body).ok()?
    else {
        return None;
    };
    Some(CingulateFeatures {
        option_group: modules.iter().any(|module| {
            module.module_id == "cingulate"
                && module.capabilities.as_ref().is_some_and(|capabilities| {
                    capabilities
                        .provides
                        .iter()
                        .any(|capability| capability == "consent-option-group/v1")
                })
        }),
        single_use: modules.iter().any(|module| {
            module.module_id == "cingulate"
                && module.capabilities.as_ref().is_some_and(|capabilities| {
                    capabilities
                        .provides
                        .iter()
                        .any(|capability| capability == "consent-single-use/v1")
                })
        }),
        no_expiry: modules.iter().any(|module| {
            module.module_id == "cingulate"
                && module.capabilities.as_ref().is_some_and(|capabilities| {
                    capabilities
                        .provides
                        .iter()
                        .any(|capability| capability == "consent-no-expiry/v1")
                })
        }),
        secret_use_approval: modules.iter().any(|module| {
            module.module_id == "cingulate"
                && module.capabilities.as_ref().is_some_and(|capabilities| {
                    capabilities
                        .provides
                        .iter()
                        .any(|capability| capability == "secret-use-approval/v1")
                })
        }),
        card_picks: modules.iter().any(|module| {
            module.module_id == "cingulate"
                && module.capabilities.as_ref().is_some_and(|capabilities| {
                    capabilities
                        .provides
                        .iter()
                        .any(|capability| capability == "consent-card-picks/v1")
                })
        }),
        card_presence: modules.iter().any(|module| {
            module.module_id == "cingulate"
                && module.capabilities.as_ref().is_some_and(|capabilities| {
                    capabilities
                        .provides
                        .iter()
                        .any(|capability| capability == "card-presence/v1")
                })
        }),
        transient_preview_once: modules.iter().any(|module| {
            module.module_id == "cingulate"
                && module.capabilities.as_ref().is_some_and(|capabilities| {
                    capabilities
                        .provides
                        .iter()
                        .any(|capability| capability == "transient-preview-once/v1")
                })
        }),
        option_presence: modules.iter().any(|module| {
            module.module_id == "cingulate"
                && module.capabilities.as_ref().is_some_and(|capabilities| {
                    capabilities
                        .provides
                        .iter()
                        .any(|capability| capability == "option-presence/v1")
                })
        }),
        deny_revoke_check: modules.iter().any(|module| {
            module.module_id == "cingulate"
                && module.capabilities.as_ref().is_some_and(|capabilities| {
                    capabilities
                        .provides
                        .iter()
                        .any(|capability| capability == "deny-revoke-check/v1")
                })
        }),
        answer_uptime: modules.iter().any(|module| {
            module.module_id == "cingulate"
                && module.capabilities.as_ref().is_some_and(|capabilities| {
                    capabilities
                        .provides
                        .iter()
                        .any(|capability| capability == "answer-uptime/v1")
                })
        }),
    })
}

pub(crate) async fn discover(stream: &mut tokio::net::TcpStream) -> Option<CingulateFeatures> {
    use subc_protocol::{Frame, FrameType};
    use subc_transport::{read_frame, write_frame};
    // Each route opening reads Cingulate's catalog on its connection.
    // A missing declaration or an error is not cached across routes.
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        let request = subc_control::ClientControlRequest::CatalogList {
            module_id: Some("cingulate".into()),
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
                return (reply.header.ty == FrameType::Response)
                    .then(|| from_catalog(&reply.body))
                    .flatten();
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
        }
        self
    }
}

#[cfg(test)]
mod deny_revoke_check_tests {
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
