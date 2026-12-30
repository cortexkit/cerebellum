use serde::Deserialize;
use serde_json::{json, Value};
use subc_protocol::ErrorBody;
use tokio::{
    task::spawn_blocking,
    time::{timeout_at, Instant},
};

use super::{
    deadline_exceeded, module_load::read_loadable_package, open_route, read_rpc_error,
    reader::CatalogReader, remaining, verify::Pin, Consumer,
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
        let verified = read_loadable_package(&mut reader, pin, deadline).await;
        if let Err(error) = &verified {
            store.health().record(pin, error);
        }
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
    store.health().clear_staged(&packages);
    Ok(json!({"ready": true}))
}

fn storage_error() -> ErrorBody {
    ErrorBody::new(
        "unavailable",
        "could not persist the verified ability package copy",
    )
}
