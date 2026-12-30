//! Login facts for the agent's browser profiles, not cookie or page inspection.
//!
//! A profile is keyed by its agent project and durable/disposable profile name.
//! Signing out does not erase a previously observed login. Only an orderly end
//! can narrow the temporary mark made for an open handoff.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use cerebellum_core::format_floor::{DurableFormat, FormatFloor};
use serde::{Deserialize, Serialize};

use crate::deleted_fonso::EndedAgents;

pub const SIGNED_IN_FORMAT: DurableFormat = DurableFormat::new("browser-signed-in-domains", 1);
const FILE_NAME: &str = "signed-in-domains.json";
static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SignedInCoverage {
    Complete,
    Incomplete,
    // Older readers reject this word and treat the store as unreadable. Writing
    // Complete while the window is open would let an older build miss a login.
    HandoffOpen,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProfileFacts {
    domains: BTreeSet<String>,
    signed_in_coverage: SignedInCoverage,
    profile_uuid: Option<String>,
    #[serde(skip)]
    handoff_id: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandoffMark {
    agent: String,
    profile: String,
    id: u64,
}

#[derive(Debug, Default)]
pub struct LoginJournalEvidence {
    pub domains: BTreeSet<String>,
}

impl LoginJournalEvidence {
    pub fn from_export(export: &str, agent: &str, profile: &str, uuid: &str) -> Self {
        let mut evidence = Self::default();
        legacy_logins(
            export,
            |logged_agent, logged_profile, logged_uuid, domain| {
                if logged_agent == agent
                    && logged_profile == profile
                    && logged_uuid.is_none_or(|known| known == uuid)
                {
                    evidence.domains.insert(domain);
                }
            },
        );
        evidence
    }
}

fn legacy_logins(export: &str, mut record: impl FnMut(&str, &str, Option<&str>, String)) {
    for row in export
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
    {
        if !matches!(
            (
                row["capability"].as_str(),
                row["payload"]["outcome"].as_str()
            ),
            (Some("browser.present"), Some("login_observed"))
                | (Some("browser.import_login"), Some("transferred"))
        ) {
            continue;
        }
        let identity = &row["identity"];
        let Some(agent) = identity["agent_project_id"].as_str() else {
            continue;
        };
        let Some(domain) = row["payload"]["origin"]
            .as_str()
            .and_then(SignedInDomains::domain)
        else {
            continue;
        };
        let uuid = identity["profile_uuid"].as_str();
        if identity["profile_name"].as_str() == Some("default") {
            record(agent, "default", uuid, domain.clone());
        }
        if let Some(context) = identity["conversation_key"].as_str() {
            record(agent, &format!("disposable:{context}"), uuid, domain);
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct State {
    version: u64,
    profiles: BTreeMap<String, BTreeMap<String, ProfileFacts>>,
    /// Keep known facts after a failed save, but do not use them to prove that a
    /// site is signed out until the file can be saved again.
    #[serde(skip)]
    dirty: bool,
}

impl Default for State {
    fn default() -> Self {
        Self {
            version: SIGNED_IN_FORMAT.version,
            profiles: BTreeMap::new(),
            dirty: false,
        }
    }
}

enum LoadError {
    Unavailable(String),
    Damaged(Vec<u8>, String),
}

fn load(path: &Path) -> Result<State, LoadError> {
    let bytes = match fs::read(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(State::default()),
        Err(error) => return Err(LoadError::Unavailable(error.to_string())),
        Ok(bytes) => bytes,
    };
    let value: serde_json::Value = match serde_json::from_slice(&bytes) {
        Ok(value) => value,
        Err(error) => return Err(LoadError::Damaged(bytes, error.to_string())),
    };
    if let Some(version) = value["version"].as_u64() {
        if version != SIGNED_IN_FORMAT.version {
            return Err(LoadError::Unavailable(
                "unsupported signed-in domains version".into(),
            ));
        }
    }
    let mut state: State = match serde_json::from_value(value) {
        Ok(state) => state,
        Err(error) => return Err(LoadError::Damaged(bytes, error.to_string())),
    };
    if state
        .profiles
        .values()
        .flat_map(|profiles| profiles.values())
        .flat_map(|facts| facts.domains.iter())
        .any(|domain| crate::public_suffix::registrable_domain(domain).as_deref() != Some(domain))
    {
        return Err(LoadError::Damaged(bytes, "invalid signed-in domain".into()));
    }
    // A restart loses the first cookie reading and the sites seen in closed
    // tabs. No later handoff can finish the one the old process left open.
    for facts in state
        .profiles
        .values_mut()
        .flat_map(|profiles| profiles.values_mut())
    {
        if facts.signed_in_coverage == SignedInCoverage::HandoffOpen {
            facts.signed_in_coverage = SignedInCoverage::Incomplete;
        }
    }
    Ok(state)
}

fn archive_damaged(directory: &Path, bytes: &[u8]) -> io::Result<()> {
    loop {
        let archive = directory.join(format!(
            "{FILE_NAME}.corrupt.{}.{}",
            std::process::id(),
            TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        match cerebellum_core::private_fs::create_new_file(&archive) {
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
            Ok(mut file) => {
                // Preserve the damaged bytes before the live file is replaced.
                let written = file.write_all(bytes).and_then(|()| file.sync_all());
                drop(file);
                if let Err(error) = written {
                    let _ = fs::remove_file(archive);
                    return Err(error);
                }
                #[cfg(not(windows))]
                cerebellum_core::private_fs::sync_directory(directory)?;
                return Ok(());
            }
        }
    }
}

/// Shared by authorization, the login handoff and the install-time grant check.
/// An unreadable store makes typing require consent rather than guessing signed out.
#[derive(Debug)]
pub struct SignedInDomains {
    path: Option<PathBuf>,
    // Only the managed browser directory belongs to us. Never change the
    // backup setting of a caller's arbitrary parent passed to `open`.
    #[cfg(target_os = "macos")]
    protect_managed_browser: Option<fn(&Path) -> bool>,
    floor: FormatFloor,
    state: Mutex<Result<State, String>>,
    /// Nothing is recorded for these. Asked with the state locked, which the
    /// removal of a deleted agent locks after it marked the agent as ended, so
    /// the removal finds every record that was made before.
    ended: EndedAgents,
}

impl Default for SignedInDomains {
    fn default() -> Self {
        Self {
            path: None,
            #[cfg(target_os = "macos")]
            protect_managed_browser: None,
            floor: FormatFloor::isolated(),
            state: Mutex::new(Ok(State::default())),
            ended: EndedAgents::default(),
        }
    }
}

impl SignedInDomains {
    /// Opening a missing store creates neither the file nor its format floor.
    pub fn open(path: PathBuf) -> Self {
        let state = load(&path).map_err(|error| match error {
            LoadError::Unavailable(reason) | LoadError::Damaged(_, reason) => reason,
        });
        Self {
            floor: FormatFloor::governing(&path),
            path: Some(path),
            #[cfg(target_os = "macos")]
            protect_managed_browser: None,
            state: Mutex::new(state),
            ended: EndedAgents::default(),
        }
    }

    /// Record nothing for the agents in this set, which the caller can add to.
    pub fn with_ended_agents(mut self, ended: EndedAgents) -> Self {
        self.ended = ended;
        self
    }

    fn refuse_ended(&self, agent: &str) -> Result<(), String> {
        if self.ended.contains(agent) {
            return Err("the agent no longer exists".into());
        }
        Ok(())
    }

    pub fn with_format_floor(mut self, floor: FormatFloor) -> Self {
        self.floor = floor;
        self
    }

    pub fn production(#[cfg(target_os = "macos")] protect: fn(&Path) -> bool) -> Self {
        match cerebellum_core::platform_dirs::data_home() {
            Some(home) => Self::at_browser_root(
                &cerebellum_core::format_floor::module_directory(&home).join("browser"),
                #[cfg(target_os = "macos")]
                protect,
            ),
            None => Self {
                state: Mutex::new(Err("no absolute data home".into())),
                ..Self::default()
            },
        }
    }

    pub fn at_browser_root(
        root: &Path,
        #[cfg(target_os = "macos")] protect: fn(&Path) -> bool,
    ) -> Self {
        Self {
            #[cfg(target_os = "macos")]
            protect_managed_browser: Some(protect),
            ..Self::open(root.join(FILE_NAME))
        }
    }

    /// Keep facts from the old browser record before its file is removed. Even
    /// a readable record can't establish that every past sign-in was captured.
    pub fn migrate_legacy(
        &self,
        export: &str,
        profiles: Vec<(String, String, String)>,
    ) -> Result<(), String> {
        let mut locked = self
            .state
            .lock()
            .map_err(|_| "signed-in domains lock poisoned".to_string())?;
        let state = locked.as_mut().map_err(|error| error.clone())?;
        for (agent, profile, uuid) in profiles {
            if self.ended.contains(&agent) {
                continue;
            }
            let facts = state
                .profiles
                .entry(agent)
                .or_default()
                .entry(profile)
                .or_insert_with(|| ProfileFacts {
                    domains: BTreeSet::new(),
                    signed_in_coverage: SignedInCoverage::Incomplete,
                    profile_uuid: None,
                    handoff_id: None,
                });
            if facts
                .profile_uuid
                .as_deref()
                .is_some_and(|known| known != uuid)
            {
                facts.domains.clear();
                facts.signed_in_coverage = SignedInCoverage::Incomplete;
            }
            facts.profile_uuid = Some(uuid);
        }
        legacy_logins(export, |agent, name, logged_uuid, domain| {
            if self.ended.contains(agent) {
                return;
            }
            let Some(facts) = state
                .profiles
                .get_mut(agent)
                .and_then(|profiles| profiles.get_mut(name))
            else {
                return;
            };
            if facts.signed_in_coverage == SignedInCoverage::Incomplete
                && facts
                    .profile_uuid
                    .as_deref()
                    .is_some_and(|uuid| logged_uuid.is_none_or(|known| known == uuid))
            {
                facts.domains.insert(domain);
            }
        });
        self.persist(state)
    }

    /// Use the domain-grant PSL matcher, including private suffix boundaries.
    pub fn domain(origin: &str) -> Option<String> {
        let canonical = crate::classification::canonical_grant_origin(origin)?;
        let (_, authority) = canonical.split_once("://")?;
        let host = authority.split(':').next()?;
        if authority.starts_with('[') || host.parse::<std::net::IpAddr>().is_ok() {
            return None;
        }
        crate::public_suffix::registrable_domain(host)
    }

    pub fn profile_name(identity: &cerebellum_core::identity::RouteIdentity) -> String {
        match identity.profile_disposition {
            cerebellum_core::identity::ProfileDisposition::Disposable => {
                format!("disposable:{}", identity.conversation_key)
            }
            _ => "default".to_string(),
        }
    }

    /// Old registry and journal formats cannot prove complete login history.
    /// Only an observed creation of a new empty profile starts complete.
    pub fn initialize_profile(
        &self,
        agent: &str,
        profile: &str,
        uuid: &str,
        fresh: bool,
    ) -> Result<(), String> {
        let mut locked = self
            .state
            .lock()
            .map_err(|_| "signed-in domains lock poisoned".to_string())?;
        self.refuse_ended(agent)?;
        let state = locked.as_mut().map_err(|error| error.clone())?;
        let profiles = state.profiles.entry(agent.to_string()).or_default();
        let coverage = if fresh {
            SignedInCoverage::Complete
        } else {
            SignedInCoverage::Incomplete
        };
        match profiles.get_mut(profile) {
            // Only another, new and empty profile starts over. The same profile
            // keeps its cookies, so it keeps what is recorded about it.
            Some(facts)
                if facts
                    .profile_uuid
                    .as_deref()
                    .map_or(!fresh, |known| known == uuid) =>
            {
                facts.profile_uuid = Some(uuid.to_string());
            }
            _ => {
                profiles.insert(
                    profile.to_string(),
                    ProfileFacts {
                        domains: BTreeSet::new(),
                        signed_in_coverage: coverage,
                        profile_uuid: Some(uuid.to_string()),
                        handoff_id: None,
                    },
                );
            }
        }
        self.persist(state)
    }

    pub fn contains_profile(&self, agent: &str, profile: &str) -> bool {
        match self.state.lock() {
            Ok(locked) => match locked.as_ref() {
                Ok(state) if !state.dirty => state
                    .profiles
                    .get(agent)
                    .is_some_and(|profiles| profiles.contains_key(profile)),
                _ => true,
            },
            Err(_) => true,
        }
    }

    pub fn is_signed_in(&self, agent: &str, profile: &str, origin: &str) -> bool {
        let Some(domain) = Self::domain(origin) else {
            return true;
        };
        match self.state.lock() {
            Ok(state) => match state.as_ref() {
                Ok(state) if !state.dirty => state
                    .profiles
                    .get(agent)
                    .and_then(|profiles| profiles.get(profile))
                    .is_none_or(|facts| {
                        facts.signed_in_coverage != SignedInCoverage::Complete
                            || facts.domains.contains(&domain)
                    }),
                _ => true,
            },
            Err(_) => true,
        }
    }

    /// A page read can include embedded documents and pixels from other sites.
    /// Until capture provenance is complete, any login in the profile makes its
    /// returned page content private. Incomplete history cannot prove no login,
    /// and neither can a missing record. Only a profile with complete login
    /// history and no recorded login domains is known clean.
    pub fn has_login_evidence(&self, agent: &str, profile: &str) -> bool {
        match self.state.lock() {
            Ok(state) => match state.as_ref() {
                Ok(state) if !state.dirty => state
                    .profiles
                    .get(agent)
                    .and_then(|profiles| profiles.get(profile))
                    .is_none_or(|facts| {
                        facts.signed_in_coverage != SignedInCoverage::Complete
                            || !facts.domains.is_empty()
                    }),
                _ => true,
            },
            Err(_) => true,
        }
    }

    /// Record a person signing in, a copied browser login, or vault credentials
    /// about to be inserted into a page, whether or not they are submitted.
    pub fn record(&self, agent: &str, profile: &str, origin: &str) -> Result<(), String> {
        self.record_login(agent, profile, origin, false).map(|_| ())
    }

    /// Record that the person is about to get this browser's window. They may
    /// sign in anywhere in the profile. A mark may be narrowed only by the
    /// handoff that made it and only if the previous history was complete.
    pub fn record_handoff(
        &self,
        agent: &str,
        profile: &str,
        origin: &str,
    ) -> Result<Option<HandoffMark>, String> {
        self.record_login(agent, profile, origin, true)
    }

    fn record_login(
        &self,
        agent: &str,
        profile: &str,
        origin: &str,
        handoff: bool,
    ) -> Result<Option<HandoffMark>, String> {
        let domain = Self::domain(origin);
        let mut locked = self
            .state
            .lock()
            .map_err(|_| "signed-in domains lock poisoned".to_string())?;
        self.refuse_ended(agent)?;
        if locked.is_err() {
            if let Some(path) = &self.path {
                *locked = match load(path) {
                    Ok(state) => Ok(state),
                    Err(LoadError::Unavailable(reason)) => Err(reason),
                    Err(LoadError::Damaged(bytes, _)) => {
                        // The damaged copy contains the same private site names
                        // as its replacement. Check before writing either one.
                        let directory = self.directory_for_write(path)?;
                        archive_damaged(directory, &bytes)
                            .map(|()| State {
                                // Without trusted login facts, no existing profile is known clean.
                                dirty: true,
                                ..State::default()
                            })
                            .map_err(|error| error.to_string())
                    }
                };
            }
        }
        let state = locked.as_mut().map_err(|error| error.clone())?;
        let facts = state
            .profiles
            .entry(agent.to_string())
            .or_default()
            .entry(profile.to_string())
            .or_insert_with(|| ProfileFacts {
                domains: BTreeSet::new(),
                signed_in_coverage: SignedInCoverage::Incomplete,
                profile_uuid: None,
                handoff_id: None,
            });
        let previous = facts.signed_in_coverage;
        let mut mark = None;
        // IP addresses and origins without a registrable domain still cannot
        // prove the profile clean after credentials reach it.
        if domain.is_none() || (handoff && previous == SignedInCoverage::HandoffOpen) {
            facts.signed_in_coverage = SignedInCoverage::Incomplete;
            facts.handoff_id = None;
        } else if handoff && previous == SignedInCoverage::Complete {
            let id = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
            facts.signed_in_coverage = SignedInCoverage::HandoffOpen;
            facts.handoff_id = Some(id);
            mark = Some(HandoffMark {
                agent: agent.into(),
                profile: profile.into(),
                id,
            });
        }
        let inserted = domain
            .as_ref()
            .is_some_and(|domain| facts.domains.insert(domain.clone()));
        let changed = facts.signed_in_coverage != previous || inserted;
        if changed || state.dirty {
            if let Err(error) = self.persist(state) {
                // The handoff cannot show its window. Do not let a failed
                // save turn the next successful handoff into a second one.
                if let Some(facts) = state
                    .profiles
                    .get_mut(agent)
                    .and_then(|profiles| profiles.get_mut(profile))
                    .filter(|facts| {
                        mark.as_ref()
                            .is_some_and(|mark| facts.handoff_id == Some(mark.id))
                    })
                {
                    facts.signed_in_coverage = previous;
                    facts.handoff_id = None;
                    if let Some(domain) = domain.filter(|_| inserted) {
                        facts.domains.remove(&domain);
                    }
                }
                return Err(error);
            }
        }
        Ok(mark)
    }

    pub fn finish_handoff(&self, mark: HandoffMark, domains: Option<BTreeSet<String>>) {
        let Ok(mut locked) = self.state.lock() else {
            return;
        };
        if self.ended.contains(&mark.agent) {
            return;
        }
        let Ok(state) = locked.as_mut() else { return };
        let Some(facts) = state
            .profiles
            .get_mut(&mark.agent)
            .and_then(|profiles| profiles.get_mut(&mark.profile))
        else {
            return;
        };
        if facts.handoff_id != Some(mark.id) {
            return;
        }
        facts.handoff_id = None;
        if let Some(domains) = domains.filter(|domains| {
            domains.iter().all(|domain| {
                crate::public_suffix::registrable_domain(domain).as_deref() == Some(domain)
            })
        }) {
            facts.signed_in_coverage = SignedInCoverage::Complete;
            facts.domains.extend(domains);
        } else {
            facts.signed_in_coverage = SignedInCoverage::Incomplete;
        }
        if self.persist(state).is_err() {
            // Until a later save succeeds, the store refuses to prove a site
            // signed out. A restart also treats a surviving open mark as incomplete.
            if let Some(facts) = state
                .profiles
                .get_mut(&mark.agent)
                .and_then(|profiles| profiles.get_mut(&mark.profile))
            {
                facts.signed_in_coverage = SignedInCoverage::Incomplete;
            }
        }
    }

    /// Every agent that the file names.
    pub fn agents(&self) -> BTreeSet<String> {
        match self.state.lock() {
            Ok(locked) => locked.as_ref().map_or_else(
                |_| BTreeSet::new(),
                |state| state.profiles.keys().cloned().collect(),
            ),
            Err(_) => BTreeSet::new(),
        }
    }

    /// Remove what is known about the browsers of an agent that no longer
    /// exists. Returns how many browsers that were.
    pub fn remove_agent(&self, agent: &str) -> Result<usize, String> {
        let mut locked = self
            .state
            .lock()
            .map_err(|_| "signed-in domains lock poisoned".to_string())?;
        let state = locked.as_mut().map_err(|error| error.clone())?;
        let Some(removed) = state.profiles.remove(agent) else {
            return Ok(0);
        };
        if let Err(error) = self.persist(state) {
            // The file may still have the row, so keep it for the next attempt.
            state.profiles.insert(agent.to_owned(), removed);
            return Err(error);
        }
        Ok(removed.len())
    }

    fn persist(&self, state: &mut State) -> Result<(), String> {
        let result = self.save(state);
        state.dirty = result.is_err();
        result
    }

    fn directory_for_write<'a>(&self, path: &'a Path) -> Result<&'a Path, String> {
        let directory = path
            .parent()
            .ok_or("signed-in domains path has no parent")?;
        #[cfg(target_os = "macos")]
        if self
            .protect_managed_browser
            .is_some_and(|protect| !protect(directory))
        {
            // The service holds the lock for this folder. If it disappeared,
            // don't recreate it without its index or write the format file.
            return Err("browser backup exclusion unavailable".to_owned());
        }
        Ok(directory)
    }

    fn save(&self, state: &State) -> Result<(), String> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        let directory = self.directory_for_write(path)?;
        self.floor
            .raise(SIGNED_IN_FORMAT)
            .map_err(|e| e.to_string())?;
        cerebellum_core::private_fs::create_dir_all(directory).map_err(|e| e.to_string())?;
        let temporary = directory.join(format!(
            ".{FILE_NAME}.{}.{}.tmp",
            std::process::id(),
            TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        let written = (|| -> Result<(), String> {
            let bytes = serde_json::to_vec(state).map_err(|e| e.to_string())?;
            let mut file = cerebellum_core::private_fs::create_new_file(&temporary)
                .map_err(|e| e.to_string())?;
            file.write_all(&bytes)
                .and_then(|_| file.sync_all())
                .map_err(|e| e.to_string())?;
            drop(file);
            fs::rename(&temporary, path).map_err(|e| e.to_string())?;
            // Windows cannot flush the directory through std::fs::File.
            #[cfg(not(windows))]
            fs::File::open(directory)
                .and_then(|file| file.sync_all())
                .map_err(|e| e.to_string())?;
            Ok(())
        })();
        if written.is_err() {
            let _ = fs::remove_file(temporary);
        }
        written
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn windows_persists_and_reopens_login_evidence() {
        let scratch = cortexkit_test_support::ScratchDir::new("windows-signed-in-domains");
        let path = scratch.join(FILE_NAME);
        let store = SignedInDomains::open(path.clone());
        store
            .initialize_profile("agent", "default", "fresh", true)
            .unwrap();
        assert!(!store.has_login_evidence("agent", "default"));
        store
            .record("agent", "default", "https://example.com")
            .unwrap();
        drop(store);
        let reopened = SignedInDomains::open(path);
        assert!(reopened.is_signed_in("agent", "default", "https://example.com"));
        assert!(!reopened.is_signed_in("agent", "default", "https://example.org"));
    }

    #[test]
    fn login_domains_use_private_psl_boundaries_and_ignore_ports() {
        let store = SignedInDomains::default();
        store
            .initialize_profile("agent", "default", "new-agent-profile", true)
            .unwrap();
        store
            .initialize_profile("other-agent", "default", "new-other-profile", true)
            .unwrap();
        store
            .record("agent", "default", "https://app.alice.github.io:8443")
            .unwrap();
        assert!(store.is_signed_in("agent", "default", "http://other.alice.github.io"));
        assert!(!store.is_signed_in("agent", "default", "https://bob.github.io"));
        assert!(!store.is_signed_in("other-agent", "default", "https://alice.github.io"));
        store
            .record("agent", "default", "http://login.example.co.uk")
            .unwrap();
        assert!(store.is_signed_in("agent", "default", "https://account.example.co.uk"));
    }

    #[test]
    fn login_evidence_without_a_registrable_domain_is_not_clean() {
        let store = SignedInDomains::default();
        store
            .initialize_profile("agent", "default", "fresh", true)
            .unwrap();
        assert!(!store.has_login_evidence("agent", "default"));
        store
            .record("agent", "default", "https://127.0.0.1:8443")
            .unwrap();
        assert!(store.has_login_evidence("agent", "default"));
    }

    #[test]
    fn a_damaged_login_store_is_kept_beside_its_careful_replacement() {
        let scratch = cortexkit_test_support::ScratchDir::new("signed-in-domains-corrupt");
        let path = scratch.join(FILE_NAME);
        fs::write(&path, b"corrupt").unwrap();
        let store = SignedInDomains::open(path.clone());
        assert!(store.is_signed_in("agent", "default", "https://example.com"));
        assert!(store
            .record_handoff("agent", "default", "https://example.com")
            .is_ok());
        let archive = fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|entry| entry.unwrap())
            .find(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("signed-in-domains.json.corrupt.")
            })
            .unwrap();
        assert_eq!(fs::read(archive.path()).unwrap(), b"corrupt");
        let reopened = SignedInDomains::open(path);
        assert!(reopened.is_signed_in("agent", "default", "https://example.org"));
        assert!(reopened.is_signed_in("another-agent", "default", "https://example.org"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_managed_root_that_fails_the_backup_guard_is_not_written() {
        let scratch = cortexkit_test_support::ScratchDir::new("signed-in-backup");
        let browser = scratch.join("browser");
        fs::create_dir(&browser).unwrap();
        let store = SignedInDomains::at_browser_root(&browser, |directory| {
            assert_eq!(directory.file_name().unwrap(), "browser");
            false
        });
        assert_eq!(
            store.record("agent", "default", "https://example.org"),
            Err("browser backup exclusion unavailable".into())
        );
        assert_eq!(fs::read_dir(browser).unwrap().count(), 0);
    }

    #[test]
    fn the_next_login_record_retries_a_failed_save_without_losing_facts() {
        let scratch = cortexkit_test_support::ScratchDir::new("signed-in-domains-save");
        let path = scratch.join(FILE_NAME);
        let store = SignedInDomains::open(path.clone());
        // A directory at the destination makes the otherwise valid save fail.
        fs::create_dir(&path).unwrap();
        assert!(store
            .initialize_profile("agent", "default", "fresh", true)
            .is_err());
        assert!(store
            .record("agent", "default", "https://example.com")
            .is_err());
        assert!(store.is_signed_in("agent", "default", "https://example.net"));
        fs::remove_dir(&path).unwrap();
        store
            .record("agent", "default", "https://example.org")
            .unwrap();

        let reopened = SignedInDomains::open(path);
        assert!(reopened.is_signed_in("agent", "default", "https://example.com"));
        assert!(reopened.is_signed_in("agent", "default", "https://example.org"));
        assert!(!reopened.is_signed_in("agent", "default", "https://example.net"));
    }

    #[test]
    fn an_unknown_store_version_is_not_replaced() {
        let scratch = cortexkit_test_support::ScratchDir::new("signed-in-domains-newer");
        let path = scratch.join(FILE_NAME);
        let bytes = br#"{"version":42,"profiles":{}}"#;
        fs::write(&path, bytes).unwrap();
        let store = SignedInDomains::open(path.clone());
        assert!(store
            .record_handoff("agent", "default", "https://example.com")
            .is_err());
        assert!(store.is_signed_in("agent", "default", "https://example.org"));
        assert_eq!(fs::read(path).unwrap(), bytes);
    }

    #[test]
    fn an_open_handoff_cannot_be_read_as_complete_by_the_previous_reader() {
        #[derive(Debug, Deserialize, PartialEq, Eq)]
        #[serde(rename_all = "snake_case")]
        enum PreviousCoverage {
            Complete,
            Incomplete,
        }

        let scratch = cortexkit_test_support::ScratchDir::new("handoff-old-reader");
        let path = scratch.join(FILE_NAME);
        let store = SignedInDomains::open(path.clone());
        store
            .initialize_profile("agent", "default", "fresh", true)
            .unwrap();
        let mark = store
            .record_handoff("agent", "default", "https://example.com")
            .unwrap()
            .unwrap();
        let previous = || {
            let value: serde_json::Value =
                serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            serde_json::from_value::<PreviousCoverage>(
                value["profiles"]["agent"]["default"]["signed_in_coverage"].clone(),
            )
        };
        assert!(previous().is_err());
        store.finish_handoff(mark, Some(BTreeSet::new()));
        assert_eq!(previous().unwrap(), PreviousCoverage::Complete);
        assert!(!store.is_signed_in("agent", "default", "https://example.org"));
    }
}
