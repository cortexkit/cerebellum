//! Names of the sources and reply planes used when recording private reads.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    PersonBrowser,
    DesktopApp,
    SignedInSite,
    Unattributed,
}

#[derive(Clone, Copy, Debug)]
pub enum ReplyPlane {
    PersonBrowser,
    DesktopApp,
    /// The agent's own browser, answering the call that read the page: the
    /// calling route's profile is the one that was read.
    OwnBrowser,
    /// A retained own-browser reply replayed by call key. Retained replies are
    /// found by principal and call key alone, so the receiving route's profile
    /// may not be the one that read the page; it always counts as a signed-in
    /// site.
    OwnBrowserReplay,
}
