//! Translated requests; the translator and its tool catalog are supplied by the module.

use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidFlatRequest {
    pub field: String,
    pub reason: &'static str,
    pub remedy: Option<&'static str>,
}

/// A translated request for a handler. The browser supplies its own key type.
#[derive(Debug, Clone, PartialEq)]
pub enum FlatDispatch<Key> {
    Computer {
        capability: String,
        arguments: Value,
    },
    Browser {
        capability: String,
        arguments: Value,
    },
    /// `open_tab` in the agent's own browser: the navigation that starts it.
    /// Never served while that browser runs.
    BrowserOpenTab {
        arguments: Value,
    },
    BrowserKey {
        key: Key,
        arguments: Value,
    },
    UserBrowser {
        action: String,
        capability: Option<String>,
        arguments: Value,
    },
    Management {
        method: &'static str,
        params: Value,
    },
}
