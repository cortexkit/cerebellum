use super::{
    cdp_error_text, AttachedTarget, CdpNavigationDriver, CdpPipeIo, Duration, Instant, Map,
    NavigationClock, NavigationDriveError, SystemNavigationClock, Value,
};

impl<IO: CdpPipeIo> CdpNavigationDriver<IO> {
    pub fn present(
        &mut self,
        context_key: &str,
        deadline_ms: u64,
    ) -> Result<(), NavigationDriveError> {
        let mut clock = SystemNavigationClock;
        let deadline = clock
            .now()
            .checked_add(Duration::from_millis(deadline_ms))
            .ok_or(NavigationDriveError::CdpFailure)?;
        let attachment = self.present_attachment(context_key, deadline, &mut clock)?;
        self.activate_page(attachment, deadline, &mut clock)
    }

    #[cfg(all(windows, windows_agent_browser_reviewed))]
    pub(crate) fn present_windowed(
        &mut self,
        context_key: &str,
        deadline: Instant,
    ) -> Result<(), NavigationDriveError> {
        use serde_json::json;

        let mut clock = SystemNavigationClock;
        let attachment = self.present_attachment(context_key, deadline, &mut clock)?;
        // Chrome starts without a window. Require the attached target to have
        // one and restore it from minimized or fullscreen before activation.
        let window = self.command(
            "Browser.getWindowForTarget",
            Some(Map::from_iter([(
                "targetId".into(),
                Value::String(attachment.target_id.clone()),
            )])),
            None,
            deadline,
            None,
            &mut clock,
        );
        self.check_window_open()?;
        let window = window?;
        let invalid = || NavigationDriveError::CdpFailure.at_step("Browser.getWindowForTarget");
        let id = window
            .get("windowId")
            .and_then(Value::as_i64)
            .ok_or_else(invalid)?;
        let state = window
            .get("bounds")
            .and_then(|bounds| bounds.get("windowState"))
            .and_then(Value::as_str)
            .ok_or_else(invalid)?;
        if state != "normal" {
            let bounds = self.command(
                "Browser.setWindowBounds",
                Some(Map::from_iter([
                    ("windowId".into(), json!(id)),
                    ("bounds".into(), json!({"windowState":"normal"})),
                ])),
                None,
                deadline,
                None,
                &mut clock,
            );
            self.check_window_open()?;
            bounds?;
        }
        self.activate_page(attachment, deadline, &mut clock)
    }

    fn present_attachment(
        &mut self,
        context_key: &str,
        deadline: Instant,
        clock: &mut SystemNavigationClock,
    ) -> Result<AttachedTarget, NavigationDriveError> {
        self.ensure_attached(context_key, deadline, clock)?;
        self.attachment
            .clone()
            .ok_or(NavigationDriveError::CdpFailure)
    }

    fn activate_page(
        &mut self,
        attachment: AttachedTarget,
        deadline: Instant,
        clock: &mut SystemNavigationClock,
    ) -> Result<(), NavigationDriveError> {
        let fronted = self.command_response(
            "Page.bringToFront",
            None,
            Some(attachment.session_id),
            deadline,
            None,
            None,
            clock,
        )?;
        if let Some(error) = fronted.error {
            return Err(NavigationDriveError::CommandFailed {
                error_text: cdp_error_text(error),
            });
        }

        // Page.bringToFront selects the tab inside Chrome. On macOS the window
        // server may still keep another application's window above Chrome, so
        // activate the owning target as the second, browser-wide nudge.
        let mut params = Map::new();
        params.insert("targetId".into(), Value::String(attachment.target_id));
        let activated = self.command_response(
            "Target.activateTarget",
            Some(params),
            None,
            deadline,
            None,
            None,
            clock,
        );
        self.check_window_open()?;
        let activated = activated?;
        if let Some(error) = activated.error {
            return Err(NavigationDriveError::CommandFailed {
                error_text: cdp_error_text(error),
            });
        }
        Ok(())
    }
}
