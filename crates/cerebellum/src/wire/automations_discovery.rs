use super::*;
use crate::AcceptedBindFacts;
use cortexkit_role_tool_provider::ops;
use serde::Deserialize;
use std::marker::PhantomData;
use subc_protocol::Principal;

pub(crate) fn is_basal(principal: Option<&Principal>) -> bool {
    matches!(principal, Some(Principal::Reserved { module_id }) if module_id == "basal")
}

pub(crate) fn applies(facts: &AcceptedBindFacts) -> bool {
    facts.surface == RouteSurface::Tools
        && facts.scope.is_none()
        && is_basal(facts.principal.as_ref())
}

#[derive(Deserialize)]
#[serde(tag = "name", deny_unknown_fields)]
enum Request {
    #[serde(rename = "role.describe")]
    Describe {
        call_key: String,
        #[serde(rename = "arguments", deserialize_with = "object")]
        _arguments: Empty,
    },
    #[serde(rename = "tool.catalog")]
    Catalog {
        call_key: String,
        #[serde(deserialize_with = "object")]
        arguments: CatalogArguments,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Empty {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CatalogArguments {
    #[serde(rename = "params", deserialize_with = "object")]
    _params: Empty,
    #[serde(default, deserialize_with = "present")]
    preset: bool,
}

// Serde structs also accept positional arrays unless the decoder requires a map.
fn object<'de, D: Deserializer<'de>, T: Deserialize<'de>>(decoder: D) -> Result<T, D::Error> {
    struct Object<T>(PhantomData<T>);
    impl<'de, T: Deserialize<'de>> Visitor<'de> for Object<T> {
        type Value = T;

        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("a JSON object")
        }

        fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<T, A::Error> {
            T::deserialize(serde::de::value::MapAccessDeserializer::new(map))
        }
    }
    decoder.deserialize_map(Object(PhantomData))
}

fn present<'de, D: Deserializer<'de>>(decoder: D) -> Result<bool, D::Error> {
    IgnoredAny::deserialize(decoder).map(|_| true)
}

fn valid_read_key(key: &str) -> bool {
    subc_protocol::tool_call::validate_call_key(key).is_ok()
        && key
            .strip_prefix("basal-catalog-read-")
            .and_then(|tail| tail.split_once('-'))
            .is_some_and(|(nanos, sequence)| {
                [nanos, sequence]
                    .into_iter()
                    .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
            })
}

fn checked(frame: &Frame) -> Result<&'static str, ErrorBody> {
    // Typed fields reject repeated members instead of letting JSON's last value win.
    if !frame.header.flags.is_binary() {
        let mut decoder = serde_json::Deserializer::from_slice(&frame.body);
        match object(&mut decoder).and_then(|request| decoder.end().map(|()| request)) {
            Ok(Request::Describe { call_key, .. }) if valid_read_key(&call_key) => {
                return Ok(ops::ROLE_DESCRIBE);
            }
            Ok(Request::Catalog {
                call_key,
                arguments,
            }) if valid_read_key(&call_key) => {
                return if arguments.preset {
                    Err(tool_provider::no_catalog_variants("preset"))
                } else {
                    Ok(ops::TOOL_CATALOG)
                };
            }
            _ => {}
        }
    }
    Err(ErrorBody::new(
        "principal_denied",
        "an unscoped Automations tools route serves only install-time role and catalog discovery",
    ))
}

fn address(frame: &Frame) -> (u8, u16, u32, u64) {
    let header = &frame.header;
    (header.ver, header.channel, header.epoch, header.corr)
}

pub(super) async fn preflight(
    frame: &Frame,
    writer: &mpsc::Sender<Frame>,
) -> Result<ControlFlow<(), Option<Arc<tool_display::Timing>>>, ModuleError> {
    if let Err(error) = checked(frame) {
        tool_provider::send_error(error, address(frame), writer).await?;
        return Ok(ControlFlow::Break(()));
    }
    Ok(ControlFlow::Continue(None))
}

pub(crate) async fn serve(
    frame: &Frame,
    writer: &mpsc::Sender<Frame>,
    planes: &Planes,
) -> Result<(), ModuleError> {
    let name = match checked(frame) {
        Ok(name) => name,
        Err(error) => return tool_provider::send_error(error, address(frame), writer).await,
    };
    // The source uses call keys to correlate reads, not to recover a tool call.
    // Pass only the validated discovery operation and arguments to the provider.
    let arguments = if name == ops::ROLE_DESCRIBE {
        json!({})
    } else {
        json!({"params":{}})
    };
    let request = json!({"name": name, "arguments": arguments});
    tool_provider::serve(request.as_object().unwrap(), address(frame), writer, planes).await
}

pub(crate) fn handle_lifecycle(frame: &Frame, planes: &Planes) -> bool {
    let (_, channel, epoch, corr) = address(frame);
    if channel == 0
        || !matches!(frame.header.ty, FrameType::Cancel | FrameType::Goodbye)
        || !planes
            .routes
            .get(channel, epoch)
            .as_ref()
            .is_some_and(applies)
    {
        return false;
    }
    // Discovery never parks a call, so closing the transport does not settle any records.
    if frame.header.ty == FrameType::Goodbye {
        planes.routes.remove(channel, epoch);
        planes.cancellations.cancel_route(channel, epoch);
    } else if let Some(handle) = planes.cancellations.get((channel, epoch, corr)) {
        handle.cancel();
    }
    true
}
