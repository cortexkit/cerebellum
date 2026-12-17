use std::collections::BTreeMap;

use cerebellum_ability::app_command::AppCommand;
use serde::de::{MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GrantRow {
    pub agent_id: String,
    pub ability: String,
    #[serde(deserialize_with = "object")]
    pub reach: Reach,
    pub reach_digest: String,
    pub acts_allowed: bool,
    #[serde(deserialize_with = "object")]
    pub picks: Picks,
    pub granted_at_ms: u64,
    /// Assigned by the store. Only rows with a machine identity go to disk.
    #[serde(deserialize_with = "optional_string")]
    pub machine_uuid: Option<String>,
}

impl GrantRow {
    pub fn durable(&self) -> bool {
        self.machine_uuid.is_some()
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Picks {
    pub apps: Vec<String>,
    pub sites: Vec<String>,
    pub stores: BTreeMap<String, Vec<String>>,
}

/// A snapshot of the whole manifest reach, including identities for other systems.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reach {
    #[serde(deserialize_with = "objects")]
    pub apps: Vec<AppReach>,
    pub sites: Vec<String>,
    pub stores: Vec<String>,
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "objects"
    )]
    pub app_commands: Vec<AppCommandReach>,
}

/// A checked command declaration as recorded in a grant's reach snapshot.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppCommandReach {
    pub platform: String,
    pub app: String,
    pub command: String,
    pub operation: String,
    pub outside: bool,
}

impl AppCommandReach {
    pub(crate) fn matches(&self, command: AppCommand) -> bool {
        let spec = command.spec();
        self.platform == spec.platform
            && self.app == spec.app
            && self.command == spec.command
            && self.outside == spec.outside
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppReach {
    pub title: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "optional_object"
    )]
    pub macos: Option<MacosIdentity>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "optional_object"
    )]
    pub windows: Option<WindowsIdentity>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "optional_object"
    )]
    pub linux: Option<LinuxIdentity>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MacosIdentity {
    pub bundle_id: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "optional_string"
    )]
    pub team_id: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WindowsIdentity {
    pub publisher: String,
    pub exe: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LinuxIdentity {
    pub desktop_id: String,
}

fn optional_string<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error> {
    String::deserialize(deserializer).map(Some)
}

fn optional_object<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    object(deserializer).map(Some)
}

pub(super) fn objects<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Vec<T>, D::Error> {
    #[derive(Deserialize)]
    #[serde(transparent, bound(deserialize = "T: Deserialize<'de>"))]
    struct Strict<T>(#[serde(deserialize_with = "object")] T);

    Vec::<Strict<T>>::deserialize(deserializer)
        .map(|values| values.into_iter().map(|v| v.0).collect())
}

// Serde's derived struct decoder also accepts positional arrays. On disk these
// records must be objects with named members, not arrays of field values.
pub(super) fn object<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<T, D::Error> {
    struct Object<T>(std::marker::PhantomData<T>);

    impl<'de, T: Deserialize<'de>> Visitor<'de> for Object<T> {
        type Value = T;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("an object with named members")
        }

        fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<T, A::Error> {
            T::deserialize(serde::de::value::MapAccessDeserializer::new(map))
        }
    }

    deserializer.deserialize_map(Object(std::marker::PhantomData))
}
