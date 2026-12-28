//! Call operations used by the person's Chrome adapter.

use std::sync::Arc;

use cerebellum_core::call::Call;

use super::opened_tab::OpenedTab;
use crate::cingulate_client::desk::ConsentDesk;
use crate::user_browser_bridge::DispatchFence;

tokio::task_local! {
    pub(crate) static CHROME_CALL: Arc<dyn ChromeCall>;
}

pub(crate) trait ChromeCall: Call {
    fn track_browser_release(&self, handoff: Arc<DispatchFence>);
    fn track_opened_tab(&self, opened: Arc<OpenedTab>);
    fn track_consent(&self, desk: Arc<ConsentDesk>, ask_id: &str);
}
