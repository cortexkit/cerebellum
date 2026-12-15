use serde::Deserialize;
use serde_json::{json, Value};
use subc_protocol::ErrorBody;
use tokio::time::Instant;

use super::{
    module_load::read_loadable_package, open_route, read_rpc_error, reader::CatalogReader,
    remaining, review::Review, route::CatalogOpener, verify::Pin,
};

#[derive(Deserialize)]
struct Request {
    packages: Vec<CheckPin>,
}

#[derive(Deserialize)]
struct CheckPin {
    #[serde(flatten)]
    pin: Pin,
    #[serde(default)]
    status: PackageStatus,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "lowercase")]
enum PackageStatus {
    #[default]
    Added,
    Present,
}

pub(super) async fn check(
    params: Value,
    opener: Option<&dyn CatalogOpener>,
    deadline: Instant,
) -> Result<Value, ErrorBody> {
    let invalid = || ErrorBody::new("invalid_params", "check requires ability package pins");
    let Request { packages } = serde_json::from_value(params).map_err(|_| invalid())?;
    if packages.is_empty() || packages.iter().any(|entry| !entry.pin.valid()) {
        return Err(invalid());
    }

    let mut route = open_route(opener, deadline).await?;
    let mut reader = CatalogReader::new(route.as_mut(), deadline);
    let mut refusals = Vec::new();
    let mut review = Review::default();
    for CheckPin { pin, status } in &packages {
        // Verify present dependencies too, but only added abilities belong in the review.
        let package = read_loadable_package(&mut reader, pin, deadline).await;
        remaining(deadline)?;
        match package {
            Ok(package) if matches!(status, PackageStatus::Added) => {
                review.add(&package.package, pin.root, &pin.dependency_of);
            }
            Ok(_) => {}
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
