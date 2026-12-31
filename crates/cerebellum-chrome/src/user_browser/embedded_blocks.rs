//! Sites of embedded pages that the navigation guard stopped while the call
//! itself went on.
//!
//! A call can send several guarded plans, so the sites are collected until its
//! reply is ready. The extension names one only while this route holds the
//! tab, and a refused call names none: the tab may have been the reason.

use super::*;

/// More sites than this are only counted. The extension sends no more either.
const MAX_NAMED: usize = 8;

#[derive(Default)]
pub(super) struct EmbeddedBlocks {
    sites: Vec<String>,
    more: u64,
}

/// Remember what one plan's reply says was left out.
pub(super) fn note(sites: Vec<String>, more: u64) -> Result<(), Value> {
    if sites.is_empty() {
        return Ok(());
    }
    let sites = sites
        .iter()
        .take(MAX_NAMED)
        .map(|site| {
            Some(site)
                .filter(|site| site.len() <= 512)
                .and_then(|site| canonical_grant_origin(site))
                .ok_or_else(|| protocol_field_error("cdp_reply", "embedded_blocked"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let _ = EXECUTION.try_with(|execution| {
        let mut state = execution
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let blocks = &mut state.embedded_blocks;
        // Two plans can have counted the same sites, so the larger number is
        // the one that is certain.
        blocks.more = blocks.more.max(more);
        for site in sites {
            if blocks.sites.contains(&site) {
                continue;
            }
            if blocks.sites.len() < MAX_NAMED {
                blocks.sites.push(site);
            } else {
                blocks.more = blocks.more.saturating_add(1);
            }
        }
    });
    Ok(())
}

/// Name the sites in the reply of a call that finished.
pub(super) fn report(reply: &mut Value) {
    if reply["outcome"] != "ok" {
        return;
    }
    let _ = EXECUTION.try_with(|execution| {
        let state = execution
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let EmbeddedBlocks { sites, more } = &state.embedded_blocks;
        if !sites.is_empty() {
            reply["embedded_blocked"] = json!(sites);
            if *more > 0 {
                reply["embedded_blocked_more"] = json!(more);
            }
        }
    });
}
