use serde::Deserialize;
use serde_json::{json, Value};
use subc_protocol::ErrorBody;
use tokio::{
    task::spawn_blocking,
    time::{timeout_at, Instant},
};

use super::{
    deadline_exceeded, open_route, read_rpc_error,
    reader::CatalogReader,
    remaining,
    verify::{read_archive, read_package, Pin, VerifiedPackage, VerifyError},
    Consumer,
};

#[derive(Deserialize)]
struct Request {
    generation_id: String,
    packages: Vec<Pin>,
}

pub(super) async fn prefetch(
    params: Value,
    consumer: Option<&Consumer>,
    deadline: Instant,
) -> Result<Value, ErrorBody> {
    let invalid = || {
        ErrorBody::new(
            "invalid_params",
            "prefetch requires a generation and ability package pins",
        )
    };
    let Request {
        generation_id,
        packages,
    } = serde_json::from_value(params).map_err(|_| invalid())?;
    if generation_id.is_empty() || packages.is_empty() || packages.iter().any(|pin| !pin.valid()) {
        return Err(invalid());
    }

    let consumer = consumer.ok_or_else(storage_error)?;
    let store = consumer.copies.as_ref().ok_or_else(storage_error)?;
    let mut route = open_route(Some(consumer.opener.as_ref()), deadline).await?;
    let mut reader = CatalogReader::new(route.as_mut(), deadline);
    let mut staged = Vec::new();
    let mut refusals = Vec::new();
    for pin in &packages {
        let verified = read_for_prefetch(&mut reader, pin).await;
        remaining(deadline)?;
        match verified {
            Ok(package) if refusals.is_empty() => {
                let store = store.clone();
                let write = spawn_blocking(move || {
                    remaining(deadline)?;
                    store.stage(package).map_err(|_| storage_error())
                });
                staged.push(
                    timeout_at(deadline, write)
                        .await
                        .map_err(|_| deadline_exceeded())?
                        .map_err(|_| storage_error())??,
                );
            }
            Ok(_) => (),
            Err(error) => refusals.push(error.into_prefetch_row(pin).map_err(read_rpc_error)?),
        }
    }
    if !refusals.is_empty() {
        drop(staged);
        remaining(deadline)?;
        return Ok(json!({"ready": false, "refusals": refusals}));
    }

    // A refusal for a later package must not publish the earlier packages in the request.
    let publish = spawn_blocking(move || {
        let mut holds = Vec::with_capacity(staged.len());
        for copy in staged {
            remaining(deadline)?;
            holds.push(copy.publish().map_err(|_| storage_error())?);
        }
        Ok::<_, ErrorBody>(holds)
    });
    let _holds = timeout_at(deadline, publish)
        .await
        .map_err(|_| deadline_exceeded())?
        .map_err(|_| storage_error())??;
    remaining(deadline)?;
    Ok(json!({"ready": true}))
}

pub(super) async fn read_for_prefetch(
    reader: &mut CatalogReader<'_>,
    pin: &Pin,
) -> Result<VerifiedPackage, VerifyError> {
    read_archive(reader, pin).await?;
    read_package(reader, pin).await
}

fn storage_error() -> ErrorBody {
    ErrorBody::new(
        "unavailable",
        "could not persist the verified ability package copy",
    )
}
