use super::*;

impl BrowserSessions {
    /// Give back a launch slot whose launch failed before readiness.
    pub fn abandon_launch_slot(&self, route_key: &str) {
        self.abandon_matching_launch_slot(route_key, None);
    }

    pub(crate) fn abandon_launch_attempt(&self, route_key: &str, session_id: &str) {
        self.abandon_matching_launch_slot(route_key, Some(session_id));
    }

    fn abandon_matching_launch_slot(&self, route_key: &str, session_id: Option<&str>) {
        let removed = {
            let mut registry = recovered(self.registry());
            let Some(route) = registry.routes.get_mut(route_key) else {
                return;
            };
            let Some(cell) = route.active.as_ref() else {
                return;
            };
            // Marked while the registry lock is still held, so an
            // establishment that already found this session sees it abandoned
            // and hands its browser back instead of installing it.
            {
                let mut meta = recovered(cell.meta());
                if meta.lifecycle != Lifecycle::Launching
                    || session_id.is_some_and(|expected| expected != cell.browser_session_id)
                {
                    return;
                }
                meta.lifecycle = Lifecycle::Abandoned;
            }
            route.active.take()
        };
        if let Some(cell) = removed {
            cell.notify();
        }
        self.registry.1.notify_all();
    }
}
