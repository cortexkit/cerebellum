use super::*;

impl<IO: CdpPipeIo> CdpNavigationDriver<IO> {
    pub fn cookie_names_for_origin(
        &mut self,
        context_key: &str,
        origin: &str,
        deadline_ms: u64,
    ) -> Result<BTreeSet<String>, NavigationDriveError> {
        let mut clock = SystemNavigationClock;
        let deadline = clock
            .now()
            .checked_add(Duration::from_millis(deadline_ms))
            .ok_or(NavigationDriveError::CdpFailure)?;
        self.ensure_attached(context_key, deadline, &mut clock)?;
        let attachment = self
            .attachment
            .clone()
            .ok_or(NavigationDriveError::CdpFailure)?;
        let mut params = Map::new();
        params.insert(
            "urls".into(),
            Value::Array(vec![Value::String(origin.to_string())]),
        );
        let result = self.command(
            "Network.getCookies",
            Some(params),
            Some(attachment.session_id),
            deadline,
            None,
            &mut clock,
        )?;
        let cookies = result
            .get("cookies")
            .and_then(Value::as_array)
            .ok_or(NavigationDriveError::CdpFailure)?;
        cookies
            .iter()
            .map(|cookie| {
                cookie
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .ok_or(NavigationDriveError::CdpFailure)
            })
            .collect()
    }

    /// The request `Cookie:` header Chrome would send to `url`, in the order
    /// CDP returns the cookies. Only `browser.capture_login` builds this header,
    /// and only through the capture browser. The header type cannot be formatted
    /// or serialized, so the value cannot leave through an error or a reply.
    pub fn cookie_request_header_for_url(
        &mut self,
        context_key: &str,
        url: &str,
        deadline_ms: u64,
    ) -> Result<
        Result<crate::login_capture::CookieHeader, crate::login_capture::CookieHeaderError>,
        NavigationDriveError,
    > {
        let mut clock = SystemNavigationClock;
        let deadline = clock
            .now()
            .checked_add(Duration::from_millis(deadline_ms))
            .ok_or(NavigationDriveError::CdpFailure)?;
        self.ensure_attached(context_key, deadline, &mut clock)?;
        let attachment = self
            .attachment
            .clone()
            .ok_or(NavigationDriveError::CdpFailure)?;
        let mut params = Map::new();
        params.insert(
            "urls".into(),
            Value::Array(vec![Value::String(url.to_string())]),
        );
        let result = self.command(
            "Network.getCookies",
            Some(params),
            Some(attachment.session_id),
            deadline,
            None,
            &mut clock,
        )?;
        let cookies = result
            .get("cookies")
            .and_then(Value::as_array)
            .ok_or(NavigationDriveError::CdpFailure)?;
        let pairs = cookies
            .iter()
            .map(|cookie| {
                Some((
                    cookie.get("name").and_then(Value::as_str)?,
                    cookie.get("value").and_then(Value::as_str)?,
                ))
            })
            .collect::<Option<Vec<_>>>()
            .ok_or(NavigationDriveError::CdpFailure)?;
        Ok(crate::login_capture::CookieHeader::from_pairs(pairs))
    }
}
