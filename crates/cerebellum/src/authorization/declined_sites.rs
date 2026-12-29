use std::collections::VecDeque;
use std::sync::{Mutex, PoisonError};

/// The oldest note goes first.
const MAX_DECLINED: usize = 1024;

/// The sites that the person answered "Don't allow" about, per conversation.
///
/// Such an answer saves no rule: the next call asks again. But a login that was
/// allowed for good long ago mustn't sign a Fonso in on a site that the person
/// has just said no to, so this remembers the no until the person allows the site
/// or the conversation's browser ends.
#[derive(Debug, Default)]
pub(crate) struct DeclinedSites(Mutex<VecDeque<(String, String)>>);

impl DeclinedSites {
    pub(crate) fn note(&self, conversation: &str, origins: &[String]) {
        self.allowed(conversation, origins);
        let mut notes = self.lock();
        for origin in origins {
            if notes.len() == MAX_DECLINED {
                notes.pop_front();
            }
            notes.push_back((conversation.to_owned(), origin.clone()));
        }
    }

    pub(crate) fn allowed(&self, conversation: &str, origins: &[String]) {
        self.lock()
            .retain(|(noted, origin)| noted != conversation || !origins.contains(origin));
    }

    pub(crate) fn end_conversation(&self, conversation: &str) {
        self.lock().retain(|(noted, _)| noted != conversation);
    }

    pub(crate) fn contains(&self, conversation: &str, origin: &str) -> bool {
        self.lock()
            .iter()
            .any(|(noted, declined)| noted == conversation && declined == origin)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, VecDeque<(String, String)>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_no_lasts_until_the_site_is_allowed_or_the_conversation_ends() {
        let sites = |names: &[&str]| {
            names
                .iter()
                .map(|&name| name.to_owned())
                .collect::<Vec<_>>()
        };
        let declined = DeclinedSites::default();
        declined.note("one", &sites(&["https://a.example", "https://b.example"]));
        declined.note("two", &sites(&["https://a.example"]));
        declined.allowed("one", &sites(&["https://a.example"]));
        assert!(!declined.contains("one", "https://a.example"));
        assert!(declined.contains("one", "https://b.example"));
        assert!(declined.contains("two", "https://a.example"));
        declined.end_conversation("one");
        assert!(!declined.contains("one", "https://b.example"));
        assert!(declined.contains("two", "https://a.example"));
    }
}
