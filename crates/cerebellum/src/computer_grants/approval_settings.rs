use crate::website_access::WebsiteAccessMode;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ApprovalSettings {
    pub(crate) browser_all_sites: bool,
    pub(crate) user_browser_all_sites: bool,
    pub(crate) signed_apps: bool,
    /// The default of this type, before any settings have been read, is off, so
    /// that each action asks. The setting's own default is on.
    #[cfg(takeover_timed_approval_reviewed)]
    pub(crate) takeover_timed: bool,
    pub(crate) device_check: bool,
    pub(crate) website_access: WebsiteAccessMode,
}
