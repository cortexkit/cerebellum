//! Whole-module tests of the owned browser and the person's browser bridge.

mod own;
mod person;
mod website_access_tests;

use cerebellum::for_tests::browsers::*;
use cerebellum::*;
#[cfg(all(windows, windows_agent_browser_reviewed))]
use cerebellum_browser::for_tests::{browser_fixture_outline_refs, test_browser};
use cerebellum_core::call_context;
use cerebellum_core::identity::RouteSurface;
use cerebellum_permissions::{
    consent_card, grant_enforcement, grant_revokes, permission_cards, permission_revoke,
    permission_scope, website_access,
};
#[cfg(all(windows, windows_agent_browser_reviewed))]
use serde_json::{json, Value};
#[cfg(all(windows, windows_agent_browser_reviewed))]
use std::sync::Arc;
use subc_protocol::session::ModuleControlResponse;
#[cfg(any(unix, all(windows, windows_agent_browser_reviewed)))]
use subc_protocol::Flags;
#[cfg(unix)]
use subc_protocol::PROTOCOL_VERSION;
use subc_protocol::{Frame, FrameType};
