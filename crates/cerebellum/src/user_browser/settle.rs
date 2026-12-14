use super::*;
use state_text::action_report::{self, Readback, READBACK};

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

pub(super) async fn readback(
    context: &Context<'_>,
    tab: &str,
    before: &Document,
    once: &InvocationGrant,
    destinations: &BTreeMap<String, InvocationGrant>,
    reply: &mut Value,
) -> bool {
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
        if landed.interaction != before.interaction {
            return Err(read_again(false));
        }
        let origin = origin(&landed.committed.url)?;
        let grant = destinations.get(&origin).unwrap_or(once);
        if !context.granted(
            &origin,
            Severity::new(1, false, false),
            &BTreeSet::new(),
            Some(grant),
        ) {
            return Err(refusal("landing_site_not_authorized"));
        }
        bind_observer_continuity(landed.observer_continuity);
        Ok((landed, grant))
    }
    .await;
    let Ok((landed, grant)) = ready else {
        action_report::add_to_reply(reply, None, false);
        return false;
    };
    let settled = observe(context, tab, &landed).await.unwrap_or(false);
    let read = Readback {
        before: outline,
        navigated: before.committed.loader_id != landed.committed.loader_id,
    };
    let read_args = json!({"max_bytes":cerebellum_computer::app_state::render::MAX_DIFF_BYTES});
    let page = READBACK
        .scope(
            read,
            capture(context, tab, &read_args, &landed, grant, None),
        )
        .await;
    action_report::add_to_reply(reply, page.as_ref().ok(), settled);
    if let Ok(page) = page {
        prompts::add(reply, page["needs_person"].clone());
        settled && !readback_changed(before, &landed, &page)
    } else {
        false
    }
}

fn readback_changed(before: &Document, landed: &Document, page: &Value) -> bool {
    before.committed != landed.committed
        || page["state_text"] != state_text::action_report::NO_CHANGE
}
