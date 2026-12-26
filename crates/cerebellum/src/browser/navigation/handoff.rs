//! Read sign-in evidence from the Fonso's own Chrome profile.

use super::*;
use crate::browser_signed_in::SignedInDomains;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use zeroize::Zeroizing;

#[cfg(all(test, target_os = "linux"))]
mod real_chrome_test;

const MAX_DOMAINS: usize = 4096;
const MAX_TABS: usize = 64;
const MAX_COOKIES: usize = 4096;
const MAX_URL_BYTES: usize = 64 * 1024;
// Chrome normally keeps at most 50 entries. If an entry survives from the
// previous history reading, we have not lost the whole list between readings.
const CHROME_HISTORY_LIMIT: usize = 50;

#[derive(Clone, Copy, PartialEq, Eq)]
enum HistoryRead {
    Opening,
    Sample,
    Ending,
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct CookieKey {
    name: String,
    domain: String,
    path: String,
    partition: Option<(String, bool)>,
}

type CookieDigests = BTreeMap<CookieKey, [u8; 32]>;

#[derive(Default)]
pub(super) struct Evidence {
    domains: BTreeSet<String>,
    before: CookieDigests,
    histories: BTreeMap<String, BTreeSet<i64>>,
    context: Option<String>,
    incomplete: bool,
}

impl Evidence {
    pub(super) fn mark_incomplete(&mut self) {
        self.incomplete = true;
    }

    fn note_domain(&mut self, domain: String) {
        if self.domains.len() == MAX_DOMAINS && !self.domains.contains(&domain) {
            self.incomplete = true;
        } else {
            self.domains.insert(domain);
        }
    }

    fn note_url(&mut self, value: &Value) -> Result<(), NavigationDriveError> {
        let url = value.as_str().ok_or(NavigationDriveError::CdpFailure)?;
        if !url.is_empty() {
            if url.len() > MAX_URL_BYTES {
                return Err(NavigationDriveError::CdpFailure);
            }
            if let Some(origin) = handoff_origin(url)? {
                if let Some(domain) = SignedInDomains::domain(&origin) {
                    self.note_domain(domain);
                }
            }
        }
        Ok(())
    }

    pub(super) fn observe(&mut self, event: &CdpEvent) {
        if !matches!(
            event.method.as_str(),
            "Target.targetCreated" | "Target.targetInfoChanged" | "Target.targetCrashed"
        ) {
            return;
        }
        if event.method == "Target.targetCrashed" {
            self.incomplete = true;
            return;
        }
        let Some(info) = event
            .params
            .as_ref()
            .and_then(|params| params.get("targetInfo"))
        else {
            self.incomplete = true;
            return;
        };
        let Some(is_profile_page) = self.is_profile_page(info) else {
            self.incomplete = true;
            return;
        };
        if is_profile_page && self.note_url(&info["url"]).is_err() {
            self.incomplete = true;
        }
    }

    fn is_profile_page(&self, info: &Value) -> Option<bool> {
        let kind = info.get("type")?.as_str()?;
        let context = match info.get("browserContextId") {
            Some(id) => Some(id.as_str()?),
            None => None,
        };
        Some(kind == "page" && context == self.context.as_deref())
    }

    fn note_history(
        &mut self,
        tab: &str,
        history: &Map<String, Value>,
        read: HistoryRead,
    ) -> Result<(), NavigationDriveError> {
        let entries = history
            .get("entries")
            .and_then(Value::as_array)
            .ok_or(NavigationDriveError::CdpFailure)?;
        if entries.len() > CHROME_HISTORY_LIMIT {
            return Err(NavigationDriveError::CdpFailure);
        }
        let current = match history.get("currentIndex").and_then(Value::as_i64) {
            Some(-1) if entries.is_empty() => None,
            Some(index) if (0..entries.len() as i64).contains(&index) => Some(index as usize),
            _ => return Err(NavigationDriveError::CdpFailure),
        };
        let mut ids = BTreeSet::new();
        let previous = self.histories.remove(tab);
        for (index, entry) in entries.iter().enumerate() {
            let id = entry["id"]
                .as_i64()
                .ok_or(NavigationDriveError::CdpFailure)?;
            if !ids.insert(id) {
                return Err(NavigationDriveError::CdpFailure);
            }
            if current == Some(index)
                || (read != HistoryRead::Opening
                    && previous.as_ref().is_none_or(|seen| !seen.contains(&id)))
            {
                self.note_url(&entry["url"])?;
            }
        }
        if ids.len() == CHROME_HISTORY_LIMIT
            && match &previous {
                Some(seen) => ids.is_disjoint(seen),
                None => read == HistoryRead::Ending,
            }
        {
            return Err(NavigationDriveError::CdpFailure);
        }
        self.histories.insert(tab.to_owned(), ids);
        Ok(())
    }

    fn note_cookie_changes(&mut self, next: CookieDigests) {
        let previous = std::mem::take(&mut self.before);
        for key in previous.keys().chain(next.keys()) {
            if previous.get(key) != next.get(key) {
                let host = key.domain.trim_start_matches('.');
                if let Some(domain) = SignedInDomains::domain(&format!("https://{host}")) {
                    self.note_domain(domain);
                }
            }
        }
        self.before = next;
    }
}

fn handoff_origin(url: &str) -> Result<Option<String>, NavigationDriveError> {
    // The browser reports a serialized URL, not user input. Blob and filesystem
    // URLs can carry an HTTP origin even though their outer scheme is different.
    let url = url
        .strip_prefix("blob:")
        .or_else(|| url.strip_prefix("filesystem:"))
        .unwrap_or(url);
    if url.starts_with("null/") {
        return Ok(None);
    }
    let (scheme, rest) = url
        .split_once(':')
        .ok_or(NavigationDriveError::CdpFailure)?;
    if !matches!(scheme, "http" | "https") {
        return Ok(None);
    }
    let authority = rest
        .strip_prefix("//")
        .and_then(|tail| tail.split(['/', '?', '#']).next())
        .and_then(|authority| authority.rsplit('@').next())
        .ok_or(NavigationDriveError::CdpFailure)?;
    crate::classification::canonical_origin(&format!("{scheme}://{authority}"))
        .map(Some)
        .ok_or(NavigationDriveError::CdpFailure)
}

type CdpDeadline = (Instant, SystemNavigationClock);

impl<IO: CdpPipeIo> CdpNavigationDriver<IO> {
    fn handoff_read(
        &mut self,
        method: &str,
        params: Option<Value>,
        session: Option<String>,
        cap: &mut CdpDeadline,
    ) -> Result<Map<String, Value>, NavigationDriveError> {
        let response = self.command_response(
            method,
            params.and_then(|mut value| value.as_object_mut().map(std::mem::take)),
            session,
            cap.0,
            None,
            None,
            &mut cap.1,
        )?;
        if response.error.is_some() {
            return Err(NavigationDriveError::CdpFailure);
        }
        response.result.ok_or(NavigationDriveError::CdpFailure)
    }

    fn handoff_history(
        &mut self,
        read: HistoryRead,
        cap: &mut CdpDeadline,
    ) -> Result<(), NavigationDriveError> {
        let list = self.handoff_read("Target.getTargets", None, None, cap)?;
        let evidence = self.handoff_evidence.as_mut().expect("observing handoff");
        let mut tabs = BTreeSet::new();
        for info in list
            .get("targetInfos")
            .and_then(Value::as_array)
            .ok_or(NavigationDriveError::CdpFailure)?
        {
            if evidence
                .is_profile_page(info)
                .ok_or(NavigationDriveError::CdpFailure)?
            {
                evidence.note_url(&info["url"])?;
                let id = info["targetId"]
                    .as_str()
                    .ok_or(NavigationDriveError::CdpFailure)?;
                if id.len() > 128 || !tabs.insert(id.to_owned()) || tabs.len() > MAX_TABS {
                    return Err(NavigationDriveError::CdpFailure);
                }
            }
        }
        evidence.histories.retain(|id, _| tabs.contains(id));
        for tab in tabs {
            self.handoff_tab_history(&tab, read, cap)?;
        }
        Ok(())
    }

    fn handoff_tab_history(
        &mut self,
        tab: &str,
        read: HistoryRead,
        cap: &mut CdpDeadline,
    ) -> Result<(), NavigationDriveError> {
        let reused = self
            .attachment
            .as_ref()
            .filter(|attachment| attachment.target_id == tab)
            .map(|attachment| attachment.session_id.clone());
        let temporary = reused.is_none();
        let session = match reused {
            Some(session) => session,
            None => self
                .handoff_read(
                    "Target.attachToTarget",
                    Some(json!({"targetId":tab,"flatten":true})),
                    None,
                    cap,
                )?
                .remove("sessionId")
                .and_then(|value| value.as_str().map(str::to_owned))
                .ok_or(NavigationDriveError::CdpFailure)?,
        };
        let history = self.handoff_read(
            "Page.getNavigationHistory",
            None,
            Some(session.clone()),
            cap,
        );
        if temporary {
            self.handoff_read(
                "Target.detachFromTarget",
                Some(json!({"sessionId":session})),
                None,
                cap,
            )?;
        }
        self.handoff_evidence
            .as_mut()
            .expect("observing handoff")
            .note_history(tab, &history?, read)
    }

    fn handoff_cookies(
        &mut self,
        cap: &mut CdpDeadline,
    ) -> Result<CookieDigests, NavigationDriveError> {
        // Chrome was launched with this profile as its default browser context.
        let mut response = self.handoff_read("Storage.getCookies", None, None, cap)?;
        let Some(Value::Array(cookies)) = response.remove("cookies") else {
            return Err(NavigationDriveError::CdpFailure);
        };
        read_cookie_digests(cookies)
    }

    pub(crate) fn begin_handoff_evidence(
        &mut self,
        route: &str,
        deadline: Instant,
    ) -> Result<(), NavigationDriveError> {
        let mut cap = (deadline, SystemNavigationClock);
        self.ensure_attached(route, cap.0, &mut cap.1)?;
        let id = self
            .attachment
            .as_ref()
            .ok_or(NavigationDriveError::CdpFailure)?
            .target_id
            .clone();
        let result = self.handoff_read(
            "Target.getTargetInfo",
            Some(json!({"targetId":id})),
            None,
            &mut cap,
        )?;
        let info = result
            .get("targetInfo")
            .and_then(Value::as_object)
            .ok_or(NavigationDriveError::CdpFailure)?;
        self.handoff_evidence = Some(Evidence {
            context: info
                .get("browserContextId")
                .and_then(Value::as_str)
                .map(str::to_owned),
            ..Evidence::default()
        });
        let started = (|| {
            self.handoff_read(
                "Target.setDiscoverTargets",
                Some(json!({"discover":true})),
                None,
                &mut cap,
            )?;
            self.handoff_history(HistoryRead::Opening, &mut cap)?;
            let before = self.handoff_cookies(&mut cap)?;
            self.handoff_evidence
                .as_mut()
                .expect("observing handoff")
                .before = before;
            Ok(())
        })();
        if started.is_err() {
            self.handoff_evidence
                .as_mut()
                .expect("observing handoff")
                .incomplete = true;
        }
        started
    }

    pub(crate) fn sample_handoff_evidence(
        &mut self,
        deadline: Instant,
    ) -> Result<(), NavigationDriveError> {
        if self
            .handoff_evidence
            .as_ref()
            .is_some_and(|evidence| !evidence.incomplete)
        {
            let result =
                self.handoff_history(HistoryRead::Sample, &mut (deadline, SystemNavigationClock));
            if result.is_err() {
                self.handoff_evidence
                    .as_mut()
                    .expect("observing handoff")
                    .incomplete = true;
            }
            result?;
        }
        Ok(())
    }

    pub(crate) fn finish_handoff_evidence(
        &mut self,
        deadline: Instant,
    ) -> Result<BTreeSet<String>, NavigationDriveError> {
        let mut cap = (deadline, SystemNavigationClock);
        let read = (|| {
            if self
                .handoff_evidence
                .as_ref()
                .is_none_or(|evidence| evidence.incomplete)
            {
                return Err(NavigationDriveError::CdpFailure);
            }
            let first = self.handoff_cookies(&mut cap)?;
            self.handoff_history(HistoryRead::Ending, &mut cap)?;
            let last = self.handoff_cookies(&mut cap)?;
            Ok((first, last))
        })();
        let stopped = self.handoff_read(
            "Target.setDiscoverTargets",
            Some(json!({"discover":false})),
            None,
            &mut cap,
        );
        let mut evidence = self
            .handoff_evidence
            .take()
            .ok_or(NavigationDriveError::CdpFailure)?;
        stopped?;
        let (first, last) = read?;
        // A cookie can be changed again while we read the tabs, even back to
        // its original value. Keep changes from both readings at handback.
        evidence.note_cookie_changes(first);
        evidence.note_cookie_changes(last);
        // Chrome may not report a short-lived URL before a tab closes, or old
        // entries in a tab restored and closed between reads. Cookie snapshots
        // miss changes undone in between or made by a request that finishes
        // after the last read. Storage other than cookies isn't read. Outside
        // the handoff the person can still find and use the Fonso's Chrome window,
        // just as when it wasn't handed over.
        if evidence.incomplete {
            Err(NavigationDriveError::CdpFailure)
        } else {
            Ok(evidence.domains)
        }
    }
}

fn read_cookie_digests(cookies: Vec<Value>) -> Result<CookieDigests, NavigationDriveError> {
    let mut found = CookieDigests::new();
    let mut valid = cookies.len() <= MAX_COOKIES;
    for mut item in cookies {
        let Some(cookie) = item.as_object_mut() else {
            valid = false;
            continue;
        };
        // Chrome's reply necessarily holds the value briefly. The handoff keeps
        // only its digest; even on a bad reply, do not log the value or keep it.
        let value = match cookie.remove("value") {
            Some(Value::String(value)) => Zeroizing::new(value),
            _ => {
                valid = false;
                continue;
            }
        };
        if valid {
            valid = cookie_key(cookie).is_some_and(|key| {
                found
                    .insert(key, Sha256::digest(value.as_bytes()).into())
                    .is_none()
            });
        }
    }
    if valid {
        Ok(found)
    } else {
        Err(NavigationDriveError::CdpFailure)
    }
}

fn cookie_key(cookie: &Map<String, Value>) -> Option<CookieKey> {
    let string = |key| cookie.get(key)?.as_str().map(str::to_owned);
    if cookie
        .get("partitionKeyOpaque")
        .is_some_and(|value| value.as_bool() != Some(false))
    {
        return None;
    }
    let partition = match cookie.get("partitionKey") {
        Some(key) => Some((
            key["topLevelSite"].as_str()?.to_owned(),
            key["hasCrossSiteAncestor"].as_bool()?,
        )),
        None => None,
    };
    let domain = string("domain")?;
    let host = domain.strip_prefix('.').unwrap_or(&domain);
    let ip = host
        .strip_prefix('[')
        .and_then(|inside| inside.strip_suffix(']'))
        .unwrap_or(host);
    if ip.parse::<std::net::IpAddr>().is_err()
        && (host.is_empty()
            || !host
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_')))
    {
        return None;
    }
    Some(CookieKey {
        name: string("name")?,
        domain,
        path: string("path")?,
        partition,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tab_history(ids: std::ops::Range<i64>) -> Map<String, Value> {
        let entries: Vec<_> = ids
            .map(|id| json!({"id": id, "url": format!("https://site-{id}.test/")}))
            .collect();
        Map::from_iter([
            ("currentIndex".into(), json!(entries.len() as i64 - 1)),
            ("entries".into(), json!(entries)),
        ])
    }

    #[test]
    fn a_full_history_uses_the_most_recent_sample_and_keeps_only_sites_seen_in_the_handoff() {
        let mut evidence = Evidence::default();
        evidence
            .note_history("tab", &tab_history(0..50), HistoryRead::Opening)
            .unwrap();
        assert_eq!(evidence.domains, BTreeSet::from(["site-49.test".into()]));
        let mut sample = tab_history(25..75);
        sample.insert("currentIndex".into(), json!(1));
        evidence
            .note_history("tab", &sample, HistoryRead::Sample)
            .unwrap();
        evidence
            .note_history("tab", &tab_history(50..100), HistoryRead::Ending)
            .unwrap();
        assert_eq!(
            evidence.domains,
            std::iter::once(26)
                .chain(49..100)
                .map(|id| format!("site-{id}.test"))
                .collect()
        );
    }

    #[test]
    fn a_full_final_history_without_an_entry_from_the_last_read_may_have_lost_a_site() {
        let mut evidence = Evidence::default();
        evidence
            .note_history("old", &tab_history(0..50), HistoryRead::Opening)
            .unwrap();
        assert!(evidence
            .note_history("old", &tab_history(50..100), HistoryRead::Ending)
            .is_err());
        assert!(evidence
            .note_history("unseen", &tab_history(0..50), HistoryRead::Ending)
            .is_err());
        assert!(evidence
            .note_history("new", &tab_history(0..49), HistoryRead::Ending)
            .is_ok());
        assert!(evidence
            .note_history("sampled", &tab_history(0..50), HistoryRead::Sample)
            .is_ok());
    }

    #[test]
    fn handoff_cookie_changes_include_replaced_values_new_names_new_paths_and_removals() {
        let cookie = |domain, name, path, value| json!({"domain":domain,"name":name,"path":path,"value":value});
        let same = cookie(".unchanged.test", "session", "/", "same");
        let before = read_cookie_digests(vec![
            same.clone(),
            cookie(".login.example.org", "session", "/", "before"),
            cookie("removed.test", "session", "/", "same"),
            cookie("path.test", "session", "/", "same"),
        ])
        .unwrap();
        let after = read_cookie_digests(vec![
            same,
            cookie(".login.example.org", "session", "/", "after"),
            cookie("new.test", "session", "/", "same"),
            cookie("path.test", "session", "/new", "same"),
        ])
        .unwrap();
        let mut evidence = Evidence {
            before,
            ..Evidence::default()
        };
        evidence.note_cookie_changes(after);
        assert_eq!(
            evidence.domains,
            BTreeSet::from(
                ["example.org", "removed.test", "new.test", "path.test"].map(str::to_owned)
            )
        );
    }

    #[test]
    fn handoff_cookie_changes_seen_during_the_final_reads_are_not_lost() {
        let cookie =
            |domain, value| json!({"domain":domain,"name":"session","path":"/","value":value});
        let original = || cookie("restored.test", "original");
        let before = read_cookie_digests(vec![original()]).unwrap();
        let first = read_cookie_digests(vec![
            cookie("restored.test", "changed"),
            cookie("short.test", "new"),
        ])
        .unwrap();
        let last = read_cookie_digests(vec![original(), cookie("last.test", "new")]).unwrap();
        let mut evidence = Evidence {
            before,
            ..Evidence::default()
        };
        evidence.note_cookie_changes(first);
        evidence.note_cookie_changes(last);
        assert_eq!(
            evidence.domains,
            BTreeSet::from(["restored.test", "short.test", "last.test"].map(str::to_owned))
        );
    }

    #[test]
    fn a_cookie_read_is_incomplete_if_a_value_or_cookie_identity_cannot_be_read() {
        let found = json!({"domain":"cookie.test","name":"name","path":"/","value":"one"});
        assert!(read_cookie_digests(vec![found.clone(), found.clone()]).is_err());
        assert!(read_cookie_digests(vec![
            json!({"domain":"cookie.test","name":"name","path":"/"})
        ])
        .is_err());
        assert!(read_cookie_digests(vec![found; MAX_COOKIES + 1]).is_err());
    }
}
