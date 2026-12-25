//! Connected-peer evidence belongs to a document, not a DNS name or a grant.

use std::{net::IpAddr, sync::OnceLock};

use crate::classification::{canonical_grant_origin, canonical_origin_from_url};
use crate::network::{address_policy, AddressPolicy};

/// Ephemeral evidence copied with committed document identities, never stored
/// in a grant or exposed as a tool result.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DocumentNetwork {
    pub remote_ip_address: Option<IpAddr>,
    pub private_origin_seen: bool,
}

impl DocumentNetwork {
    pub fn is_public(self, origin: &str) -> bool {
        crate::browser_standing_grants::origin_is_public(origin)
            && match self.remote_ip_address {
                Some(address) => address_is_public(address),
                // Chrome supplies no peer for synthetic service-worker documents.
                // Durable public profiles can encounter those on their first load;
                // asking on every such page would turn ordinary public browsing
                // into site consent. Retain the name-only rule unless this context
                // has seen the origin on a private peer. Residual: worker-served
                // content under a public name never seen private remains public.
                // Frames are never paused to observe their peer addresses. A first-ever
                // private out-of-process iframe can remain unknown if its response arrived
                // before its session was tracked, and keeps the name rule.
                None => !self.private_origin_seen,
            }
    }

    /// Whether the document is known to come from this computer or its network.
    /// Not the opposite of [`Self::is_public`]: an opaque origin or an unusual port
    /// is neither, and ordinary pages embed both.
    ///
    /// A local name counts at a public address, too: a company's proxy can have one, and
    /// the page behind it is still an internal one. Residual: a public name that leads to
    /// a private address counts as public in a frame whose address was never seen.
    pub(super) fn is_local(self, site: &str) -> bool {
        self.remote_ip_address
            .map_or(self.private_origin_seen, |address| {
                !address_is_public(address)
            })
            || crate::browser_standing_grants::names_local_host(site)
    }
}

/// The site an embedded document came from. A sandboxed one has no origin of its own,
/// but its address still names the site. Empty when neither says anything.
pub(super) fn frame_site(origin: &str, url: &str) -> String {
    canonical_grant_origin(origin)
        .or_else(|| canonical_origin_from_url(url))
        .unwrap_or_default()
}

pub(crate) fn address_is_public(address: IpAddr) -> bool {
    static POLICY: OnceLock<AddressPolicy> = OnceLock::new();
    POLICY
        .get_or_init(|| address_policy::fixture().expect("checked-in address policy is valid"))
        .allows(address)
}
