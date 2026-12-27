use cerebellum_computer::app_state::render::MAX_DIFF_BYTES;
use serde_json::Value;

#[derive(Clone, Copy)]
pub(crate) enum Line {
    NotSent,
    TextConfirmed,
    AppChanged,
    NoEffect,
    Unconfirmed,
    UnconfirmedPage,
    /// As `Unconfirmed`, for an action on a web page that couldn't be read afterwards,
    /// or whose effect a read soon after it can miss. So it never invites a second try.
    UnconfirmedNoPage,
    MaybeSent,
    PageChanged,
    PageUnchanged,
    ToggleOn,
    ToggleOff,
    ToggleUnchanged,
}

impl Line {
    pub(crate) const fn text(self) -> &'static str {
        match self {
            Self::NotSent => "Not sent: nothing reached the app. You can try again.",
            Self::TextConfirmed => "Done: the field now has the text.",
            Self::AppChanged => "Done: the app changed (see below).",
            Self::NoEffect => "Sent, but no change was seen. Read the state before you try again.",
            Self::Unconfirmed => "Sent, but not confirmed. Read the state before you try again; trying again may do it twice.",
            Self::UnconfirmedPage => "Sent, but not confirmed (see the page below).",
            Self::UnconfirmedNoPage => "Sent, but not confirmed. Don't repeat the action; read the page again.",
            Self::MaybeSent => "Maybe sent: the app didn't answer. Read the state before you try again; trying again may do it twice.",
            Self::PageChanged => "Sent; the page changed (see below).",
            Self::PageUnchanged => "Sent; no change on the page yet. Don't repeat the action; read the page again.",
            Self::ToggleOn => "Done: it is now on.",
            Self::ToggleOff => "Done: it is now off.",
            Self::ToggleUnchanged => "Sent, but it didn't change.",
        }
    }

    pub(crate) const fn bytes(self) -> usize {
        self.text().len() + 1
    }

    pub(crate) fn prepend(self, reply: &mut Value) {
        let body = reply["state_text"].as_str().unwrap_or_default();
        let body_budget = MAX_DIFF_BYTES - self.bytes();
        // The renderers reserve space for this line. Any later disclosures
        // share the remaining budget and must not split an element line.
        let body = if body.len() > body_budget {
            let cut = body.as_bytes()[..body_budget]
                .iter()
                .rposition(|&byte| byte == b'\n')
                .map_or(0, |index| index + 1);
            &body[..cut]
        } else {
            body
        };
        reply["state_text"] = Value::String(format!("{}\n{body}", self.text()));
    }
}

// The page report keeps room for `PageUnchanged`, whichever line it gets.
const _: () = assert!(Line::UnconfirmedPage.bytes() <= Line::PageUnchanged.bytes());
