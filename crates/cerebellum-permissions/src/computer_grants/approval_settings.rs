use crate::website_access::WebsiteAccessMode;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ApprovalSettings {
    pub browser_all_sites: bool,
    pub user_browser_all_sites: bool,
    pub signed_apps: bool,
    /// The default of this type, before any settings have been read, is off, so
    /// that each action asks. The setting's own default is on.
    #[cfg(takeover_timed_approval_reviewed)]
    pub takeover_timed: bool,
    pub device_check: bool,
    pub website_access: WebsiteAccessMode,
}
