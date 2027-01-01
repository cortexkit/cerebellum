use cerebellum_ability::{canonical::canonical_json_bytes, package::Package};
use serde::Deserialize;
use serde_json::{json, Value};
use subc_protocol::ErrorBody;
use tokio::time::Instant;

use super::{
    module_load::read_loadable_package, open_route, read_rpc_error, reader::CatalogReader,
    remaining, review::Review, verify::Pin, Consumer,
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
    replaces: Option<Pin>,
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
    consumer: Option<&Consumer>,
    deadline: Instant,
) -> Result<Value, ErrorBody> {
    let invalid = || ErrorBody::new("invalid_params", "check requires ability package pins");
    let Request { packages } = serde_json::from_value(params).map_err(|_| invalid())?;
    if packages.is_empty()
        || packages.iter().any(|entry| {
            !entry.pin.valid()
                || entry
                    .replaces
                    .as_ref()
                    .is_some_and(|replaces| !replaces.valid())
        })
    {
        return Err(invalid());
    }

    let mut route = open_route(consumer.map(|consumer| consumer.opener.as_ref()), deadline).await?;
    let mut reader = CatalogReader::new(route.as_mut(), deadline);
    let mut refusals = Vec::new();
    let mut review = Review::default();
    for CheckPin {
        pin,
        status,
        replaces,
    } in &packages
    {
        // Verify present dependencies too, but only added abilities belong in the review.
        let package = read_loadable_package(&mut reader, pin, deadline).await;
        remaining(deadline)?;
        match package {
            Ok(verified) if matches!(status, PackageStatus::Added) => {
                let package = verified.package();
                let asks_false = automatic_update(consumer, pin, replaces.as_ref(), package);
                let (root, dependency_of) = pin.review_scope();
                review.add(package, root, dependency_of, asks_false);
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

/// Code and guide changes do not need another person when the new release has
/// the same reach, per-operation acts flags, platforms, and codemode namespace
/// as the exact installed release.
fn automatic_update(
    consumer: Option<&Consumer>,
    pin: &Pin,
    replaces: Option<&Pin>,
    package: &Package,
) -> bool {
    let (Some(consumer), Some(replaces)) = (consumer, replaces) else {
        return false;
    };
    if pin.name != replaces.name {
        return false;
    }
    let Some(installations) = consumer.installations.as_ref() else {
        return false;
    };
    let applied = installations.applied_snapshot();
    let Some(installed) = applied.packages.get(&replaces.name) else {
        return false;
    };
    if installed.copy.pin != *replaces {
        return false;
    }
    let Some(copies) = consumer.copies.as_ref() else {
        return false;
    };
    let Ok(replaced) = copies.load(&installed.copy) else {
        return false;
    };
    let replaced = &replaced.package;
    canonical_member(replaced, "reach") == canonical_member(package, "reach")
        && canonical_acts(replaced) == canonical_acts(package)
        && canonical_json_bytes(&json!(replaced.namespace()))
            == canonical_json_bytes(&json!(package.namespace()))
        && canonical_member(replaced, "platforms") == canonical_member(package, "platforms")
}

fn canonical_member(package: &Package, member: &str) -> Vec<u8> {
    canonical_json_bytes(&package.manifest()[member])
}

fn canonical_acts(package: &Package) -> Vec<u8> {
    let acts: Vec<_> = package.manifest()["operations"]
        .as_array()
        .expect("validated operations")
        .iter()
        .map(|operation| &operation["acts"])
        .collect();
    canonical_json_bytes(&json!(acts))
}
