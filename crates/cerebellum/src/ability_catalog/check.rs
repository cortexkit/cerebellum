use serde::Deserialize;
use serde_json::{json, Value};
use subc_protocol::ErrorBody;
use tokio::time::{timeout_at, Instant};

use super::{
    reader::{CatalogReader, ReadError},
    review::Review,
    route::CatalogOpener,
    verify::{read_package, Pin},
};

#[derive(Deserialize)]
struct Request {
    packages: Vec<Pin>,
}

pub(super) async fn check(
    params: Value,
    opener: Option<&dyn CatalogOpener>,
    deadline: Instant,
) -> Result<Value, ErrorBody> {
    let invalid = || ErrorBody::new("invalid_params", "check requires ability package pins");
    let Request { packages } = serde_json::from_value(params).map_err(|_| invalid())?;
    if packages.is_empty() || packages.iter().any(|pin| !pin.valid()) {
        return Err(invalid());
    }

    remaining(deadline)?;
    let mut route = timeout_at(deadline, opener.ok_or_else(unavailable)?.open())
        .await
        .map_err(|_| deadline_exceeded())?
        .map_err(|_| unavailable())?;
    let mut reader = CatalogReader::new(route.as_mut(), deadline);
    let mut refusals = Vec::new();
    let mut review = Review::default();
    for pin in &packages {
        let package = read_package(&mut reader, pin).await;
        remaining(deadline)?;
        match package {
            Ok(package) => review.add(&package, pin.root, &pin.dependency_of),
            Err(error) => refusals.push(error.into_row(pin).map_err(read_rpc_error)?),
        }
    }

    let reply = if refusals.is_empty() {
        review.finish().ok_or_else(invalid)?
    } else {
        json!({"ok": false, "refusals": refusals})
    };
    remaining(deadline)?;
    Ok(reply)
}

fn remaining(deadline: Instant) -> Result<(), ErrorBody> {
    if Instant::now() >= deadline {
        return Err(deadline_exceeded());
    }
    Ok(())
}

fn read_rpc_error(error: ReadError) -> ErrorBody {
    match error {
        ReadError::Deadline => deadline_exceeded(),
        _ => unavailable(),
    }
}

fn unavailable() -> ErrorBody {
    ErrorBody::new(
        "unavailable",
        "could not read the ability package from Entorhinal",
    )
}

fn deadline_exceeded() -> ErrorBody {
    ErrorBody::new(
        "action_deadline_exceeded",
        "catalog consumer check deadline exceeded",
    )
}
