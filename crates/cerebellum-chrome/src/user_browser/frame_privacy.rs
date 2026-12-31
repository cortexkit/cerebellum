use super::*;

pub(super) const APPROVAL_REMEDY: &str =
    "Ask the person to approve the embedded site if you need to read it.";

#[derive(Clone, Copy)]
pub(super) struct ReadGrants<'a> {
    pub(super) primary: &'a InvocationGrant,
    pub(super) destinations: Option<&'a BTreeMap<String, InvocationGrant>>,
}

impl<'a> From<&'a InvocationGrant> for ReadGrants<'a> {
    fn from(primary: &'a InvocationGrant) -> Self {
        Self {
            primary,
            destinations: None,
        }
    }
}

impl ReadGrants<'_> {
    pub(super) fn covers_frame(self, context: &Context<'_>, frame: &FrameDocument) -> bool {
        let peer = context.peer_scope(&frame.origin, frame.network);
        self.covers_with_peer(context, &frame.origin, peer)
    }

    /// Whether page text or pixels from `origin` may be read. `peer` must come
    /// from the document being read: a public name can resolve to a private
    /// address, which only an approval of the site itself covers.
    pub(super) fn covers_with_peer(
        self,
        context: &Context<'_>,
        origin: &str,
        peer: PeerScope,
    ) -> bool {
        let grant = self
            .destinations
            .and_then(|grants| grants.get(origin))
            .or_else(|| (self.primary.origin == origin).then_some(self.primary));
        // Check the connected address before choosing a standing grant. An
        // unverified peer cannot use All Public Sites, but can use a site grant.
        context.granted_with_peer(
            origin,
            Severity::new(1, false, false),
            &BTreeSet::new(),
            grant,
            peer,
        )
    }
}

pub(super) fn hidden<'a>(
    context: &Context<'_>,
    document: &'a Document,
    grants: ReadGrants<'_>,
) -> BTreeMap<&'a str, Option<String>> {
    outside(document, |frame| grants.covers_frame(context, frame))
}

/// The embedded parts to black out in a picture. A permission for all public
/// sites reaches no part whose address is local or unknown, whatever else covers
/// that part's site. The text of a page leaves such a part out as well.
pub(super) fn blacked_out<'a>(
    context: &Context<'_>,
    document: &'a Document,
    grants: ReadGrants<'_>,
) -> BTreeMap<&'a str, Option<String>> {
    let only_public = context.restrict_frames(grants.primary);
    outside(document, |frame| {
        let peer = context.peer_scope(&frame.origin, frame.network);
        (!only_public || peer == PeerScope::Eligible)
            && grants.covers_with_peer(context, &frame.origin, peer)
    })
}

fn outside(
    document: &Document,
    covered: impl Fn(&FrameDocument) -> bool,
) -> BTreeMap<&str, Option<String>> {
    let mut hidden = BTreeMap::new();
    // collect_frames visits parents before their descendants. Only the first
    // denied frame in each branch gets a marker; descendants disclose nothing.
    for frame in &document.frames {
        let Some(parent) = &frame.parent_id else {
            continue;
        };
        if hidden.contains_key(parent.as_str()) {
            hidden.insert(frame.frame_id.as_str(), None);
        } else if !covered(frame) {
            let display_origin = if frame.origin == "null" {
                origin(&frame.url).ok().unwrap_or_default()
            } else {
                frame.origin.clone()
            };
            let site = display_origin
                .split_once("://")
                .map_or("an unknown site", |(_, authority)| authority);
            hidden.insert(
                frame.frame_id.as_str(),
                Some(format!("[Embedded content from {site} — not approved]")),
            );
        }
    }
    hidden
}

pub(super) fn is_marker(name: &str) -> bool {
    name.starts_with("[embedded frame not readable:") || name.starts_with("[Embedded content from ")
}

pub(super) fn disclose_missing_markers<'a>(
    text: &mut String,
    markers: impl Iterator<Item = &'a str>,
    budget: usize,
) -> bool {
    let mut seen = BTreeMap::new();
    let mut cut = false;
    for marker in markers {
        let copies = seen
            .entry(marker)
            .or_insert_with(|| text.matches(marker).count());
        if *copies > 0 {
            *copies -= 1;
            continue;
        }
        let separator = usize::from(!text.is_empty() && !text.ends_with('\n'));
        if text.len() + separator + marker.len() + 1 > budget {
            cut = true;
            continue;
        }
        if separator != 0 {
            text.push('\n');
        }
        text.push_str(marker);
        text.push('\n');
    }
    cut
}
