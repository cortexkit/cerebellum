use super::*;
pub(super) use state_text::action_report::add_to_reply;
use state_text::action_report::{Readback, READBACK};

pub(super) const METHOD: &str = "Extension.settle";

pub(super) async fn observe(
    context: &Context<'_>,
    tab: &str,
    document: &Document,
) -> Result<bool, Value> {
    let ms = context.planes.browser.navigation_settle_limit().min(30_000);
    let observed = context
        .cdp(
            tab,
            Some(document.interaction),
            vec![command(
                METHOD,
                json!({"ms":ms,"quiet_ms":crate::browser::QUIET_MS}),
            )],
        )
        .await?;
    observed.results[0]["settled"]
        .as_bool()
        .ok_or_else(|| protocol_field_error(METHOD, "settled"))
}

/// What the page read is for.
pub(super) enum Purpose {
    /// The report of an action that ended as `ok`. `result_line` keeps room
    /// for the line that says what was sent.
    Report { result_line: bool },
    /// The page as it is after input that could not be confirmed.
    Unconfirmed,
}

/// One read of the page after input, for a reply about that input.
pub(super) enum Read {
    /// No page text was requested: the document could not be observed, is not
    /// covered by an approval, or the person used it.
    NotReady,
    /// The page was observed and covered, but its text could not be captured.
    Failed,
    Page {
        page: Value,
        landed: Box<Document>,
    },
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn readback(
    context: &Context<'_>,
    tab: &str,
    before: &Document,
    once: &InvocationGrant,
    destinations: &BTreeMap<String, InvocationGrant>,
    acted: Option<&str>,
    settled: bool,
    reply: &mut Value,
) -> bool {
    let input_sent = reply["outcome"] == "ok" && reply["input_dispatched"] == true;
    let purpose = Purpose::Report {
        result_line: input_sent,
    };
    match read(context, tab, before, once, destinations, acted, purpose).await {
        Read::NotReady => {
            add_to_reply(reply, None, false, input_sent);
            false
        }
        Read::Failed => {
            add_to_reply(reply, None, settled, input_sent);
            false
        }
        Read::Page { page, landed } => {
            add_to_reply(reply, Some(&page), settled, input_sent);
            prompts::add(reply, page["needs_person"].clone());
            settled && !readback_changed(before, &landed, &page)
        }
    }
}

/// Read the page after input, with only the commands a snapshot uses. Every
/// document needs an approval that covers reading it at its own address: one
/// passed here, or any other live approval this agent holds. No approval is
/// asked for.
pub(super) async fn read(
    context: &Context<'_>,
    tab: &str,
    before: &Document,
    once: &InvocationGrant,
    destinations: &BTreeMap<String, InvocationGrant>,
    acted: Option<&str>,
    purpose: Purpose,
) -> Read {
    let outline = {
        let state = context.target().state();
        state
            .snapshot_order
            .iter()
            .rev()
            .filter_map(|id| state.snapshots.get(id))
            .find_map(|snapshot| {
                (snapshot.route == context.route
                    && snapshot.tab == tab
                    && snapshot.connection == context.connection
                    && snapshot.interaction == before.interaction
                    && snapshot.observer_continuity == before.observer_continuity
                    && snapshot.document == before.committed)
                    .then(|| snapshot.outline.clone())
                    .flatten()
            })
    };
    let ready = async {
        let landed = context.observed_document(tab).await?;
        if let Some(error_page) = &landed.error_page {
            return Err(error_page.refusal());
        }
        if landed.interaction != before.interaction {
            return Err(read_again(false));
        }
        let grants = frame_privacy::ReadGrants {
            primary: once,
            destinations: Some(destinations),
        };
        let origin = origin(&landed.committed.url)?;
        // The page may have navigated since the landing check, or that check may
        // not have run at all, so authorize the document read here.
        let peer = context.peer_scope(&origin, landed.root_network());
        if !grants.covers_with_peer(context, &origin, peer) {
            return Err(peer.refusal());
        }
        bind_observer_continuity(landed.observer_continuity);
        Ok((landed, grants))
    }
    .await;
    let Ok((landed, grants)) = ready else {
        return Read::NotReady;
    };
    let (comparable, result_line) = match purpose {
        Purpose::Report { result_line } => (true, result_line),
        // Without the observer that saw the earlier outline, nothing shows
        // whether the person used the page in between, so a difference is not
        // evidence about the input. Show the whole page instead.
        Purpose::Unconfirmed => (
            landed.observer_continuity == before.observer_continuity,
            true,
        ),
    };
    let read = Readback {
        before: outline.filter(|_| comparable),
        navigated: before.committed.loader_id != landed.committed.loader_id,
        input_sent: result_line,
        acted: acted.map(str::to_owned),
    };
    let read_args = json!({"max_bytes":cerebellum_computer::app_state::render::MAX_DIFF_BYTES});
    READBACK
        .scope(
            read,
            capture(context, tab, &read_args, &landed, grants, None),
        )
        .await
        .map_or(Read::Failed, |page| Read::Page {
            page,
            landed: Box::new(landed),
        })
}

fn readback_changed(before: &Document, landed: &Document, page: &Value) -> bool {
    before.committed != landed.committed
        || page["state_text"] != state_text::action_report::NO_CHANGE
}
