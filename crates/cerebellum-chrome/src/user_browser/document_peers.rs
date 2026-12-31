use super::{json, refusal, Context, Document, InvocationGrant, Value};
use cerebellum_browser::browser::document_network::{address_is_public, DocumentNetwork};
use cerebellum_permissions::agent_grants::{AgentGrant, GrantSubject};
use std::sync::atomic::Ordering;

/// Revision 14 reports `remote_ip_address` in `frame_mappings`.
pub(super) const REQUIRE_USER_BROWSER_PUBLIC_PEERS: bool = true;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PeerScope {
    Eligible,
    Unknown,
    NonPublic,
    SiteOnly,
}

impl PeerScope {
    pub(super) fn permits(self, row: &AgentGrant) -> bool {
        self == Self::Eligible || row.subject != GrantSubject::AllSites
    }

    pub(super) fn refusal(self) -> Value {
        let mut reply = refusal("landing_site_not_authorized");
        match self {
            Self::Unknown => {
                reply["remedy"] = json!("The connected address is unknown. Ask the person to reload the Alfonso extension in Chrome and then reload the page, or ask them to approve the site itself.");
            }
            Self::NonPublic => {
                reply["remedy"] = json!("All public sites does not cover this document. Ask the person to approve the site itself.");
            }
            Self::Eligible | Self::SiteOnly => {}
        }
        reply
    }
}

impl Context<'_> {
    pub(super) fn strict_peers(&self) -> bool {
        self.target().strict_document_peers.load(Ordering::Relaxed)
    }

    pub(super) fn peer_scope(&self, origin: &str, network: DocumentNetwork) -> PeerScope {
        if !self.strict_peers() {
            return PeerScope::Eligible;
        }
        match network.remote_ip_address {
            None => PeerScope::Unknown,
            Some(address)
                if cerebellum_permissions::browser_standing_grants::origin_is_public(origin)
                    && address_is_public(address) =>
            {
                PeerScope::Eligible
            }
            Some(_) => PeerScope::NonPublic,
        }
    }

    pub(super) fn restrict_frames(&self, grant: &InvocationGrant) -> bool {
        self.strict_peers() && grant.is_all_sites()
    }
}

impl InvocationGrant {
    pub(super) fn is_all_sites(&self) -> bool {
        self.authorizing_row
            .as_ref()
            .is_some_and(|used| used.row().subject == GrantSubject::AllSites)
    }
}

impl Document {
    pub(super) fn root_network(&self) -> DocumentNetwork {
        self.frames
            .first()
            .map_or_else(Default::default, |frame| frame.network)
    }
}
