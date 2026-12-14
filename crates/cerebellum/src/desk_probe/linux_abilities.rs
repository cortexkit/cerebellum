use std::sync::Arc;

use cerebellum_ability::{package, Token};
use serde_json::{json, Value};
use subc_protocol::Frame;

use crate::{
    ability::StoreCall,
    ability_grants::{turn_on::AbilityVersion, InvocationGuard},
    Planes, TerminalArbiter,
};

/// Native ability inputs do not accept explicit scopes. Exercise the store
/// guard directly with the same ephemeral grant as the approved desk read.
pub async fn linux_ability_scope_refusal(
    planes: &Planes,
    frame: Frame,
    input: &Value,
) -> Result<(), &'static str> {
    let token = Token::Calendar;
    let facts = planes
        .routes
        .get(frame.header.channel, frame.header.epoch)
        .ok_or("desk route missing")?;
    let agent = crate::ability_use::agent(&facts).ok_or("desk agent missing")?;
    let package = package::parse_builtin(package::builtin_manifest(token))
        .map_err(|_| "calendar package invalid")?;
    let version = AbilityVersion::from_package(&package);
    let store = planes
        .management
        .ability_grants
        .as_ref()
        .ok_or("desk grant store missing")?;
    let snapshot = store
        .snapshot(agent, &version.ability)
        .map_err(|_| "desk grant lookup failed")?;
    let row = snapshot
        .row
        .filter(|row| !row.durable())
        .ok_or("ephemeral desk grant missing")?;
    let guard = InvocationGuard::bind(store, &row, snapshot.stamp, version, None, None)
        .map_err(|error| error.code())?;
    let scope = json!({token.info().scope_key: ["ck-scratch-unpicked"]});
    let call =
        StoreCall::prepare(token, "events.list", input, Some(&scope)).map_err(|(code, _)| code)?;
    let mut dispatched = false;
    let result = planes
        .management
        .abilities
        .read_guarded(
            &planes.browser,
            &facts,
            Arc::new(TerminalArbiter::new(frame)),
            call,
            &guard,
            || dispatched = true,
        )
        .await;
    let outcome = match result {
        Ok(_) => "unexpected_success",
        Err((code, _)) => code,
    };
    guard.end(outcome);
    if dispatched {
        Err("unexpected source dispatch")
    } else if outcome == "ability_out_of_reach" {
        Ok(())
    } else {
        Err(outcome)
    }
}
