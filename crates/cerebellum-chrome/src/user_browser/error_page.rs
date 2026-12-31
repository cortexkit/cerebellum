//! Chrome's own error page, shown where a page would be when it did not load.

use super::{origin, refusal, Value};
use serde_json::json;

const ERROR_PAGE_URL: &str = "chrome-error://chromewebdata/";

/// What the extension knows about an error page. Extensions before revision
/// 37, and a worker that restarted since the failure, cannot say it was a block.
#[derive(Clone, Copy, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Cause {
    /// The navigation rules stopped the page's request.
    Blocked,
    #[default]
    NotLoaded,
}

/// The tab's top document is Chrome's error page. No observer can run on it,
/// so it can never be read or acted on. Navigating away needs no observation:
/// the page holds nothing of the person's.
pub(super) struct ErrorPage {
    cause: Cause,
    site: Option<String>,
}

impl ErrorPage {
    /// Recognize an error page in a `Page.getFrameTree` result. Only error
    /// pages have an `unreachableUrl`, the address that failed to load.
    pub(super) fn from_tree(tree: &Value, cause: Option<Cause>) -> Option<Self> {
        let frame = &tree["frameTree"]["frame"];
        let failed = frame["unreachableUrl"]
            .as_str()
            .filter(|url| !url.is_empty());
        (failed.is_some() || frame["url"] == ERROR_PAGE_URL).then(|| Self {
            cause: cause.unwrap_or_default(),
            site: failed.and_then(|url| origin(url).ok()),
        })
    }

    pub(super) fn refusal(&self) -> Value {
        // The agent already learned a blocked site from the block itself. Any
        // other failed page may be one the person opened, so it isn't named.
        if let (Cause::Blocked, Some(site)) = (self.cause, &self.site) {
            let mut reply = refusal("navigation_blocked");
            reply["detail"] = json!({"attempted_origin":site});
            reply["remedy"] = json!(format!("Chrome blocked {site}, so this tab shows an error page with nothing to read. Navigate the tab to {site} again; if that site isn't approved yet, the call asks the person. You can also navigate the tab to any other site."));
            return reply;
        }
        let mut reply = refusal("navigation_failed");
        reply["remedy"] = json!("The page in this tab didn't load, so Chrome shows an error page with nothing to read. Navigate the tab to the page you need, or ask the person to reload it.");
        reply
    }
}
