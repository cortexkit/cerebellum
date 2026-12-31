//! Call operations used by the person's Chrome adapter.

use std::sync::Arc;

use cerebellum_core::call::Call;

use super::opened_tab::OpenedTab;
use crate::user_browser_bridge::DispatchFence;
use cerebellum_permissions::cingulate_client::desk::ConsentDesk;

tokio::task_local! {
    pub static CHROME_CALL: Arc<dyn ChromeCall>;
}

pub trait ChromeCall: Call {
    fn track_browser_release(&self, handoff: Arc<DispatchFence>);
    fn track_opened_tab(&self, opened: Arc<OpenedTab>);
    fn track_consent(&self, desk: Arc<ConsentDesk>, ask_id: &str);
}
