#[path = "helper_tests/offers.rs"]
mod offers;

use crate::{
    ability_grants::{
        card_picks::{OfferedPicks, PickError, PickRequest, Target},
        Reach,
    },
    ability_helper::PermissionStatus,
    for_tests::abilities::readers::{
        facts,
        helper::{fixture_helper, rows, Config, Fake},
        request,
    },
    Planes, TerminalArbiter,
};
use cerebellum_ability::{page::ScopeChoice, tokens::Token};
use serde_json::json;
use std::sync::{atomic::Ordering, Arc};
